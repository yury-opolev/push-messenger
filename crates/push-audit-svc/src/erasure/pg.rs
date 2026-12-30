//! The data keys in the hot database, as the group role `push_audit_keys`.
//!
//! The wrapped keys live in `audit.data_key`. Destroying a key deletes its row and leaves a
//! row in `audit.key_destruction`. Keys are cached for a short time, so the drain does not ask
//! the database for each record; a destruction clears the cache of the process that made it.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use push_audit::Label;
use push_audit::record::Timestamp;
use push_blob::keys::{Dek, KeyWrapper};
use push_store::{Connector, StoreOptions};
use sqlx::PgPool;
use tokio::sync::OnceCell;
use uuid::Uuid;

use super::{DataKeys, Destruction, KeyError, KeyId, KeyState, Month, generate, throwaway, unwrap};
use crate::hot::schema::HotRoles;

/// How long a key stays in the cache. Another replica may destroy it meanwhile.
const CACHE_FOR: Duration = Duration::from_secs(30);
/// The most keys the cache holds before it starts over.
const CACHE_KEYS: usize = 4096;

const LATEST: &str = "SELECT generation, wrapped FROM audit.data_key \
    WHERE subject = $1 AND month = $2 ORDER BY generation DESC LIMIT 1";
/// Makes the next key of a month: after the last live one and the last destroyed one.
const MAKE: &str = "INSERT INTO audit.data_key (subject, month, generation, wrapped) \
    SELECT $1, $2, GREATEST( \
        COALESCE((SELECT max(generation) FROM audit.data_key WHERE subject = $1 AND month = $2), 0), \
        COALESCE((SELECT max(generation) FROM audit.key_destruction \
                  WHERE subject = $1 AND month = $2), 0)) + 1, $3";
/// Serializes the makers of the keys of one account and month, until the transaction ends.
const LOCK: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1::text || $2::text, 0))";
const AFTER: &str = "SELECT max(generation) FROM audit.key_destruction \
    WHERE subject = $1 AND month = $2 AND destroyed_at >= $3";
const WRAPPED: &str = "SELECT wrapped FROM audit.data_key \
    WHERE subject = $1 AND month = $2 AND generation = $3";
const GONE: &str = "SELECT destroyed_at, reason FROM audit.key_destruction \
    WHERE subject = $1 AND month = $2 AND generation = $3";
const DESTROY: &str = "WITH gone AS ( \
        DELETE FROM audit.data_key WHERE subject = $1 AND month <= $2 AND month <> ALL($4) \
        RETURNING subject, month, generation) \
    INSERT INTO audit.key_destruction (subject, month, generation, reason) \
    SELECT subject, month, generation, $3::text FROM gone ON CONFLICT DO NOTHING \
    RETURNING month";
const MONTHS: &str = "SELECT DISTINCT month FROM audit.data_key \
    WHERE subject = $1 AND month <= $2 ORDER BY month";
const SUBJECTS: &str = "SELECT DISTINCT subject FROM audit.data_key WHERE month <= $1";
const UNRECORDED: &str = "SELECT subject, reason, array_agg(DISTINCT month ORDER BY month) \
    FROM audit.key_destruction WHERE recorded_at IS NULL GROUP BY subject, reason";
const RECORDED: &str = "UPDATE audit.key_destruction SET recorded_at = now() \
    WHERE subject = $1 AND month = ANY($2) AND recorded_at IS NULL";

#[derive(Default)]
struct Cache {
    current: HashMap<(Uuid, Month), (KeyId, Instant)>,
    keys: HashMap<KeyId, (Dek, Instant)>,
}

/// The data keys in PostgreSQL.
pub struct PgDataKeys {
    connector: Connector,
    role: String,
    wrapper: Arc<dyn KeyWrapper>,
    pool: OnceCell<PgPool>,
    cache: Mutex<Cache>,
}

impl PgDataKeys {
    /// The key store of the hot database. The pool opens on first use.
    pub fn new(
        connector: &Connector,
        roles: &HotRoles,
        wrapper: Arc<dyn KeyWrapper>,
    ) -> PgDataKeys {
        PgDataKeys {
            connector: connector.clone(),
            role: roles.keys.clone(),
            wrapper,
            pool: OnceCell::new(),
            cache: Mutex::new(Cache::default()),
        }
    }

    async fn pool(&self) -> Result<&PgPool, KeyError> {
        let options = StoreOptions {
            max_connections: 2,
            ..StoreOptions::default()
        };
        let opened = self.pool.get_or_try_init(|| async {
            self.connector
                .clone()
                .with_role(&self.role)
                .pool(&options)
                .await
        });
        Ok(opened.await?)
    }

    fn cached(&self, id: &KeyId) -> Option<Dek> {
        let cache = self.cache.lock().unwrap();
        let (key, at) = cache.keys.get(id)?;
        (at.elapsed() < CACHE_FOR).then(|| key.clone())
    }

    fn remember(&self, id: KeyId, key: &Dek) {
        let mut cache = self.cache.lock().unwrap();
        if cache.keys.len() >= CACHE_KEYS {
            *cache = Cache::default();
        }
        let now = Instant::now();
        cache.current.insert((id.subject, id.month), (id, now));
        cache.keys.insert(id, (key.clone(), now));
    }

    fn current_id(&self, subject: Uuid, month: Month) -> Option<KeyId> {
        let cache = self.cache.lock().unwrap();
        let (id, at) = cache.current.get(&(subject, month))?;
        (at.elapsed() < CACHE_FOR).then_some(*id)
    }

    async fn latest(&self, subject: Uuid, month: Month) -> Result<Option<(u32, String)>, KeyError> {
        let row: Option<(i32, String)> = sqlx::query_as(LATEST)
            .bind(subject)
            .bind(month.first_day())
            .fetch_optional(self.pool().await?)
            .await?;
        row.map(|(generation, text)| Ok((generation_of(generation)?, text)))
            .transpose()
    }

    /// Makes the first key after the last destruction, unless a maker was faster. The makers of
    /// one account and month take a lock, so two never give one generation twice.
    async fn make(&self, subject: Uuid, month: Month) -> Result<(u32, String), KeyError> {
        let (_, text) = generate(self.wrapper.as_ref()).await?;
        let mut transaction = self.pool().await?.begin().await?;
        sqlx::query(LOCK)
            .bind(subject)
            .bind(month.first_day())
            .execute(&mut *transaction)
            .await?;
        let live: Option<(i32, String)> = sqlx::query_as(LATEST)
            .bind(subject)
            .bind(month.first_day())
            .fetch_optional(&mut *transaction)
            .await?;
        if live.is_none() {
            sqlx::query(MAKE)
                .bind(subject)
                .bind(month.first_day())
                .bind(&text)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        self.latest(subject, month)
            .await?
            .ok_or_else(|| KeyError::Invalid("a new key is missing".into()))
    }

    /// The newest generation of the month destroyed at or after `at`.
    async fn destroyed_after(
        &self,
        subject: Uuid,
        month: Month,
        at: Timestamp,
    ) -> Result<Option<u32>, KeyError> {
        let found: Option<i32> = sqlx::query_scalar(AFTER)
            .bind(subject)
            .bind(month.first_day())
            .bind(at.0)
            .fetch_one(self.pool().await?)
            .await?;
        found.map(generation_of).transpose()
    }
}

fn generation_of(generation: i32) -> Result<u32, KeyError> {
    u32::try_from(generation).map_err(|_| KeyError::Invalid("a generation is negative".into()))
}

#[async_trait]
impl DataKeys for PgDataKeys {
    async fn current(&self, subject: Uuid, month: Month) -> Result<(KeyId, Dek), KeyError> {
        if let Some(id) = self.current_id(subject, month)
            && let Some(key) = self.cached(&id)
        {
            return Ok((id, key));
        }
        let (generation, text) = match self.latest(subject, month).await? {
            Some(found) => found,
            None => self.make(subject, month).await?,
        };
        let id = KeyId {
            subject,
            month,
            generation,
        };
        let key = unwrap(self.wrapper.as_ref(), &text).await?;
        self.remember(id, &key);
        Ok((id, key))
    }

    /// A cached key is trusted for [`CACHE_FOR`] only: another process may destroy it
    /// meanwhile, and records that it seals in that time stay readable only by that process.
    async fn key_for(
        &self,
        subject: Uuid,
        month: Month,
        at: Timestamp,
    ) -> Result<(KeyId, Dek), KeyError> {
        let cached = self
            .current_id(subject, month)
            .and_then(|id| Some((id, self.cached(&id)?)));
        if let Some(found) = cached {
            return Ok(found);
        }
        match self.destroyed_after(subject, month, at).await? {
            Some(generation) => throwaway(subject, month, generation),
            None => self.current(subject, month).await,
        }
    }

    /// Reads the store, never the cache: an export must see a destruction at once.
    async fn find(&self, id: &KeyId) -> Result<KeyState, KeyError> {
        let pool = self.pool().await?;
        let generation = i32::try_from(id.generation).unwrap_or(i32::MAX);
        let held: Option<String> = sqlx::query_scalar(WRAPPED)
            .bind(id.subject)
            .bind(id.month.first_day())
            .bind(generation)
            .fetch_optional(pool)
            .await?;
        if let Some(text) = held {
            let key = unwrap(self.wrapper.as_ref(), &text).await?;
            return Ok(KeyState::Live(key));
        }
        let gone: Option<(DateTime<Utc>, String)> = sqlx::query_as(GONE)
            .bind(id.subject)
            .bind(id.month.first_day())
            .bind(generation)
            .fetch_optional(pool)
            .await?;
        Ok(match gone {
            Some((at, reason)) => KeyState::Destroyed {
                at: Timestamp(at),
                reason,
            },
            None => KeyState::Missing,
        })
    }

    async fn months(&self, subject: Uuid, through: Month) -> Result<Vec<Month>, KeyError> {
        let days: Vec<NaiveDate> = sqlx::query_scalar(MONTHS)
            .bind(subject)
            .bind(through.first_day())
            .fetch_all(self.pool().await?)
            .await?;
        Ok(days.into_iter().map(Month::from_column).collect())
    }

    async fn destroy(
        &self,
        subject: Uuid,
        through: Month,
        keep: &BTreeSet<Month>,
        reason: &Label,
    ) -> Result<Vec<Month>, KeyError> {
        let keep: Vec<NaiveDate> = keep.iter().map(|month| month.first_day()).collect();
        let days: Vec<NaiveDate> = sqlx::query_scalar(DESTROY)
            .bind(subject)
            .bind(through.first_day())
            .bind(reason.as_str())
            .bind(keep)
            .fetch_all(self.pool().await?)
            .await?;
        *self.cache.lock().unwrap() = Cache::default();
        let mut months: Vec<Month> = days.into_iter().map(Month::from_column).collect();
        months.dedup();
        Ok(months)
    }

    async fn subjects_through(&self, through: Month) -> Result<Vec<Uuid>, KeyError> {
        Ok(sqlx::query_scalar(SUBJECTS)
            .bind(through.first_day())
            .fetch_all(self.pool().await?)
            .await?)
    }

    async fn unrecorded(&self) -> Result<Vec<Destruction>, KeyError> {
        let rows: Vec<(Uuid, String, Vec<NaiveDate>)> = sqlx::query_as(UNRECORDED)
            .fetch_all(self.pool().await?)
            .await?;
        Ok(rows
            .into_iter()
            .map(|(subject, reason, months)| Destruction {
                subject,
                reason,
                months: months.into_iter().map(Month::from_column).collect(),
            })
            .collect())
    }

    async fn mark_recorded(&self, subject: Uuid, months: &[Month]) -> Result<(), KeyError> {
        let days: Vec<NaiveDate> = months.iter().map(|month| month.first_day()).collect();
        sqlx::query(RECORDED)
            .bind(subject)
            .bind(days)
            .execute(self.pool().await?)
            .await?;
        Ok(())
    }
}
