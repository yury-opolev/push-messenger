//! Where the status reads its facts: the messaging database, the ledger, the hot store and the
//! archive. The traits keep [`super::build`] free of any store, and let the tests use fakes.

use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::{Day, Timestamp};
use push_store::Connector;
use sqlx::{Connection, PgConnection};

use super::{BridgeStatus, SinkHealth};
use crate::archive::ArchiveError;
use crate::archive::ledger::Ledger;
use crate::archive::read_ledger::ReadLedger;
use crate::hot::{Hot, HotDay};
use crate::sink::TrailStore;

/// How long the size of the archive is reused. Listing a large archive costs requests.
const SIZE_CACHE: Duration = Duration::from_secs(600);

const OUTBOX_DEPTH: &str = "SELECT coalesce(sum(c.queued - f.freed), 0)::bigint \
    FROM messaging.audit_capacity c \
    JOIN messaging.audit_capacity_freed f ON f.shard = c.shard";

const SINK_HEALTH: &str =
    "SELECT healthy_until, outage_since FROM messaging.audit_sink_state LIMIT 1";

#[derive(Debug, thiserror::Error)]
pub enum StatusError {
    #[error("the status cannot be read: {0}")]
    Read(String),
}

impl From<ArchiveError> for StatusError {
    fn from(error: ArchiveError) -> Self {
        StatusError::Read(error.to_string())
    }
}

/// What the start probe saw of the archive's lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockSeen {
    /// Whether the lock was proven. Local files cannot be proven.
    pub verified: bool,
    pub backend: &'static str,
    pub at: Timestamp,
}

/// The lock probe's outcome, set once at start and read by every status.
#[derive(Clone, Debug, Default)]
pub struct LockState(Arc<RwLock<Option<LockSeen>>>);

impl LockState {
    pub fn set(&self, seen: LockSeen) {
        *self
            .0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(seen);
    }

    pub fn get(&self) -> Option<LockSeen> {
        *self
            .0
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// What the bridges report about themselves.
#[async_trait]
pub trait BridgeReport: Send + Sync {
    async fn report(&self) -> Result<BridgeStatus, StatusError>;
}

/// No bridge reports yet.
pub struct NotTracked;

#[async_trait]
impl BridgeReport for NotTracked {
    async fn report(&self) -> Result<BridgeStatus, StatusError> {
        Ok(BridgeStatus::not_tracked())
    }
}

/// The days the ledger holds: the first of the chain, the latest finalized, and which days of
/// a window are finalized.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LedgerSpan {
    pub oldest_day: Option<Day>,
    pub newest_day: Option<Day>,
    pub finalized_in_window: Vec<Day>,
}

#[async_trait]
pub trait StatusSources: Send + Sync {
    async fn sink_health(&self) -> Result<SinkHealth, StatusError>;

    /// The records waiting in the outbox.
    async fn outbox_depth(&self) -> Result<i64, StatusError>;

    /// The ledger's days, and which of the `window_days` days before `today` are finalized.
    async fn ledger_span(&self, window_days: i64, today: Day) -> Result<LedgerSpan, StatusError>;

    /// The partitions of the hot store, or `None` when it is off.
    async fn hot_days(&self) -> Result<Option<Vec<HotDay>>, StatusError>;

    async fn archive_bytes(&self) -> Result<u64, StatusError>;

    fn lock(&self) -> Option<LockSeen>;

    async fn bridges(&self) -> Result<BridgeStatus, StatusError>;
}

/// The sources of a running push-audit.
pub struct PgStatusSources {
    pub connector: Connector,
    pub archive: TrailStore,
    pub hot: Hot,
    /// Whether the hot store is on at all.
    pub hot_enabled: bool,
    pub shard: u32,
    pub lock: LockState,
    pub bridges: Arc<dyn BridgeReport>,
    pub sizes: SizeCache,
}

/// The size of the archive, and when it was listed.
#[derive(Default)]
pub struct SizeCache(Mutex<Option<(Instant, u64)>>);

impl SizeCache {
    fn fresh(&self) -> Option<u64> {
        let cached = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cached
            .filter(|(at, _)| at.elapsed() < SIZE_CACHE)
            .map(|(_, bytes)| bytes)
    }

    fn store(&self, bytes: u64) {
        let mut cached = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cached = Some((Instant::now(), bytes));
    }
}

fn failed(error: sqlx::Error) -> StatusError {
    StatusError::Read(error.to_string())
}

impl PgStatusSources {
    async fn ledger(&self) -> Result<ReadLedger, StatusError> {
        Ok(ReadLedger::connect(&self.connector.options()).await?)
    }

    async fn connected(&self) -> Result<PgConnection, StatusError> {
        PgConnection::connect_with(&self.connector.options())
            .await
            .map_err(failed)
    }
}

#[async_trait]
impl StatusSources for PgStatusSources {
    async fn sink_health(&self) -> Result<SinkHealth, StatusError> {
        let mut connection = self.connected().await?;
        let row: Result<Option<(Option<DateTime<Utc>>, Option<DateTime<Utc>>)>, _> =
            sqlx::query_as(SINK_HEALTH)
                .fetch_optional(&mut connection)
                .await;
        let _ = connection.close().await;
        let (healthy_until, outage_since) = row.map_err(failed)?.unwrap_or_default();
        Ok(SinkHealth {
            healthy_until,
            outage_since,
        })
    }

    async fn outbox_depth(&self) -> Result<i64, StatusError> {
        let mut connection = self.connected().await?;
        let depth = sqlx::query_scalar(OUTBOX_DEPTH)
            .fetch_one(&mut connection)
            .await;
        let _ = connection.close().await;
        depth.map_err(failed)
    }

    async fn ledger_span(&self, window_days: i64, today: Day) -> Result<LedgerSpan, StatusError> {
        let mut ledger = self.ledger().await?;
        let span = read_span(&mut ledger, self.shard, window_days, today).await;
        let _ = ledger.close().await;
        span
    }

    async fn hot_days(&self) -> Result<Option<Vec<HotDay>>, StatusError> {
        if !self.hot_enabled {
            return Ok(None);
        }
        match self.hot.maintenance().days().await {
            Ok(days) => Ok(Some(days)),
            Err(error) => {
                tracing::warn!(hot_behind = true, error = %error, "the hot store cannot report");
                Ok(Some(Vec::new()))
            }
        }
    }

    async fn archive_bytes(&self) -> Result<u64, StatusError> {
        if let Some(bytes) = self.sizes.fresh() {
            return Ok(bytes);
        }
        let listed = self.archive.total_size("days").await;
        let bytes = listed.map_err(|error| StatusError::Read(error.to_string()))?;
        self.sizes.store(bytes);
        Ok(bytes)
    }

    fn lock(&self) -> Option<LockSeen> {
        self.lock.get()
    }

    async fn bridges(&self) -> Result<BridgeStatus, StatusError> {
        self.bridges.report().await
    }
}

async fn read_span(
    ledger: &mut dyn Ledger,
    shard: u32,
    window_days: i64,
    today: Day,
) -> Result<LedgerSpan, StatusError> {
    let oldest_day = ledger.chain_start(shard).await?.map(|start| start.day);
    let newest_day = ledger.latest_day(shard).await?.map(|latest| latest.day);
    let mut finalized_in_window = Vec::new();
    let mut next = today
        .0
        .checked_sub_days(chrono::Days::new(window_days.unsigned_abs()));
    while let Some(day) = next.map(Day).filter(|day| *day < today) {
        if ledger.finalized_day(shard, day).await?.is_some() {
            finalized_in_window.push(day);
        }
        next = day.next().map(|day| day.0);
    }
    Ok(LedgerSpan {
        oldest_day,
        newest_day,
        finalized_in_window,
    })
}
