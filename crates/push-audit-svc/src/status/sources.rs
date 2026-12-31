//! Where the status reads its facts: the messaging database, the ledger, the hot store and the
//! archive. The traits keep [`super::build`] free of any store, and let the tests use fakes.

use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::{Day, Timestamp};
use push_store::Connector;
use sqlx::{Connection, PgConnection};

use super::PgBridgeReport;
use super::{BridgeStatus, CopyQueue, Families, SinkHealth, Tiers};
use crate::archive::ArchiveError;
use crate::archive::family_size::{FamilySizes, stored_name};
use crate::archive::ledger::Ledger;
use crate::archive::read_ledger::ReadLedger;
use crate::hot::{Hot, HotDay};
use crate::lifecycle::Rules;
use crate::lock_probe::Backend;
use crate::retention::holds::{HoldBook, HoldCounts};
use crate::retention::passes::{self, PassState};
use crate::sink::TrailStore;

/// How long the size of the archive is reused. Listing a large archive costs requests.
/// The folders of the archive that count against the quota.
const ARCHIVE_FOLDERS: [&str; 3] = ["days", "manifests", "attachments"];

const SIZE_CACHE: Duration = Duration::from_secs(600);

const OUTBOX_DEPTH: &str = "SELECT coalesce(sum(c.queued - f.freed), 0)::bigint \
    FROM messaging.audit_capacity c \
    JOIN messaging.audit_capacity_freed f ON f.shard = c.shard";

const DAY_FAMILIES: &str = "SELECT family, sum(bytes)::bigint, sum(records)::bigint \
    FROM messaging.audit_day_family GROUP BY family";

const COPY_QUEUE: &str = "SELECT count(*), min(queued_at), coalesce(max(attempts), 0)::bigint \
    FROM messaging.audit_attachment_copy";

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

    /// The bytes of the archive in each tier, and whether the lifecycle policy looks late. A
    /// source without tiers reports none.
    async fn tiers(&self, _rules: &Rules) -> Result<Tiers, StatusError> {
        Ok(Tiers::default())
    }

    /// The copies of attachment bytes waiting in the queue. A source without one reports none.
    async fn copy_queue(&self) -> Result<CopyQueue, StatusError> {
        Ok(CopyQueue::default())
    }

    /// The versions under a legal hold. A source that does not know them reports none.
    async fn holds(&self) -> Result<HoldCounts, StatusError> {
        Ok(HoldCounts::default())
    }

    /// How the last retention pass ended. A source that does not know reports no pass.
    async fn retention(&self) -> Result<PassState, StatusError> {
        Ok(PassState::default())
    }

    /// The sizes of the event families. A source that does not know them reports none.
    async fn families(&self) -> Result<Families, StatusError> {
        Ok(Families::default())
    }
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

/// A value that was listed from the archive, and when.
struct Slot<T>(Mutex<Option<(Instant, T)>>);

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Slot(Mutex::new(None))
    }
}

impl<T: Clone> Slot<T> {
    fn fresh(&self) -> Option<T> {
        let cached = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (at, value) = cached.as_ref()?;
        (at.elapsed() < SIZE_CACHE).then(|| value.clone())
    }

    fn store(&self, value: T) {
        let mut cached = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cached = Some((Instant::now(), value));
    }
}

/// The size of the archive and its tiers, and when they were listed.
#[derive(Default)]
pub struct SizeCache {
    bytes: Slot<u64>,
    tiers: Slot<Tiers>,
    families: Slot<Families>,
}

fn failed(error: sqlx::Error) -> StatusError {
    StatusError::Read(error.to_string())
}

impl PgStatusSources {
    /// The sources of a running push-audit, with the lock as the start probe found it.
    pub fn live(
        connector: &Connector,
        archive: &TrailStore,
        hot: Option<Hot>,
        backend: Backend,
    ) -> PgStatusSources {
        let lock = LockState::default();
        lock.set(LockSeen {
            verified: backend.provider().is_some(),
            backend: backend.name(),
            at: Timestamp(Utc::now()),
        });
        PgStatusSources {
            connector: connector.clone(),
            archive: archive.clone(),
            hot_enabled: hot.is_some(),
            hot: hot.unwrap_or_else(Hot::none),
            shard: 0,
            lock,
            bridges: Arc::new(PgBridgeReport::new(connector.clone())),
            sizes: SizeCache::default(),
        }
    }

    /// What the archive takes against `quota.maxGb`: the days, their manifests and the copies
    /// of attachment bytes.
    async fn archive_total(&self) -> Result<u64, StatusError> {
        let mut total = 0;
        for folder in ARCHIVE_FOLDERS {
            let size = self.archive.total_size(folder).await;
            total += size.map_err(|error| StatusError::Read(error.to_string()))?;
        }
        Ok(total)
    }

    /// The sizes of the hot rows. A hot store that cannot report shows none.
    async fn hot_families(&self) -> FamilySizes {
        if !self.hot_enabled {
            return FamilySizes::default();
        }
        self.hot
            .maintenance()
            .family_sizes()
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(error = %error, "the hot store cannot report its sizes");
                FamilySizes::default()
            })
    }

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
        if let Some(bytes) = self.sizes.bytes.fresh() {
            return Ok(bytes);
        }
        let bytes = self.archive_total().await?;
        self.sizes.bytes.store(bytes);
        Ok(bytes)
    }

    fn lock(&self) -> Option<LockSeen> {
        self.lock.get()
    }

    async fn bridges(&self) -> Result<BridgeStatus, StatusError> {
        self.bridges.report().await
    }

    async fn tiers(&self, rules: &Rules) -> Result<Tiers, StatusError> {
        if let Some(tiers) = self.sizes.tiers.fresh() {
            return Ok(tiers);
        }
        let versions = self.archive.tiered("days").await;
        let versions = versions.map_err(|error| StatusError::Read(error.to_string()))?;
        let tiers = Tiers::of(&versions, rules, Utc::now());
        self.sizes.tiers.store(tiers.clone());
        Ok(tiers)
    }

    async fn copy_queue(&self) -> Result<CopyQueue, StatusError> {
        let mut connection = self.connected().await?;
        let row: Result<(i64, Option<DateTime<Utc>>, i64), _> =
            sqlx::query_as(COPY_QUEUE).fetch_one(&mut connection).await;
        let _ = connection.close().await;
        let (pending, oldest_queued_at, max_attempts) = row.map_err(failed)?;
        Ok(CopyQueue {
            pending,
            oldest_queued_at,
            max_attempts,
        })
    }

    async fn holds(&self) -> Result<HoldCounts, StatusError> {
        let mut connection = self.connected().await?;
        let counts = connection.counts().await;
        let _ = connection.close().await;
        counts.map_err(failed)
    }

    async fn retention(&self) -> Result<PassState, StatusError> {
        let mut connection = self.connected().await?;
        let state = passes::last(&mut connection).await;
        let _ = connection.close().await;
        state.map_err(failed)
    }

    async fn families(&self) -> Result<Families, StatusError> {
        if let Some(families) = self.sizes.families.fresh() {
            return Ok(families);
        }
        let mut connection = self.connected().await?;
        let rows: Result<Vec<(String, i64, i64)>, _> = sqlx::query_as(DAY_FAMILIES)
            .fetch_all(&mut connection)
            .await;
        let _ = connection.close().await;
        let mut archive = FamilySizes::default();
        for (family, bytes, records) in rows.map_err(failed)? {
            archive.add_counted(
                stored_name(&family),
                u64::try_from(bytes).unwrap_or(0),
                u64::try_from(records).unwrap_or(0),
            );
        }
        let families = Families {
            archive,
            hot: self.hot_families().await,
        };
        self.sizes.families.store(families.clone());
        Ok(families)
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
