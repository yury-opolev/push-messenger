//! The status of the trail as an admin reads it: settings, sizes against their quotas, the
//! oldest and newest day, the health of the sink, the outbox, the proof of the storage lock
//! and how far the hot store is behind.
//!
//! [`build`] only puts facts together. [`sources::StatusSources`] reads them.

pub mod bridges;
pub mod sources;

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use push_audit::record::{Day, Timestamp};
use serde::Serialize;
use serde_json::Value;

use crate::archive::family_size::FamilySizes;
use crate::lifecycle::{Lag, Rules};
use crate::quota::{self, QuotaLevel};
use crate::retention::holds::HoldCounts;
use crate::retention::passes::PassState;
use crate::sink::bucket::{ObjectVersion, Tier};
pub use bridges::PgBridgeReport;
pub use sources::{BridgeReport, LockSeen, LockState, NotTracked, StatusError, StatusSources};

const GIB: u64 = 1 << 30;

/// What the sink writer's heartbeat says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SinkHealth {
    pub healthy_until: Option<DateTime<Utc>>,
    /// The start of the outage that is open, if one is.
    pub outage_since: Option<DateTime<Utc>>,
}

/// What proves that the archive refuses changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Immutability {
    /// `verified`, or `unverified` for a store that cannot be locked, such as local files.
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<Timestamp>,
    /// The kind of archive store: `azure`, `s3`, `gcs` or `file`.
    pub backend: String,
}

/// What the agents' bridges report about their support for agent actions. Not tracked while
/// nothing reads the reports (the tests' fakes).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BridgeStatus {
    pub tracked: bool,
    #[serde(flatten)]
    pub detail: Option<BridgeDetail>,
}

impl BridgeStatus {
    pub fn not_tracked() -> Self {
        Self {
            tracked: false,
            detail: None,
        }
    }
}

/// How many agents there are, how many reported lately, and which did not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BridgeDetail {
    pub agents: i64,
    /// The agents that reported in the last seven days.
    pub reporting: i64,
    /// The agents with no report in seven days, at most 100. An agent that never connected
    /// is one of them.
    pub without_support: Vec<SilentAgent>,
}

/// An agent whose bridge did not report in seven days.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SilentAgent {
    pub agent_id: uuid::Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_report: Option<DateTime<Utc>>,
}

/// The sizes of the event families. The archive's are uncompressed sizes from the ledger,
/// which only give the shares of the archive's size. The hot store's are its rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Families {
    pub archive: FamilySizes,
    pub hot: FamilySizes,
}

/// The bytes of the archive's day objects in each tier, and the hints that the lifecycle
/// policy is late. Only an Azure archive has tiers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tiers {
    pub bytes: BTreeMap<Tier, u64>,
    pub lag: Lag,
}

impl Tiers {
    /// The tiers of `versions` as of `now`, judged by the policy `rules`.
    pub fn of(versions: &[ObjectVersion], rules: &Rules, now: DateTime<Utc>) -> Tiers {
        let mut bytes = BTreeMap::new();
        for version in versions {
            if let (Some(tier), Some(size)) = (version.tier, version.size) {
                *bytes.entry(tier).or_default() += size;
            }
        }
        Tiers {
            bytes,
            lag: rules.lag(versions, now),
        }
    }
}

/// The copies of attachment bytes that push-audit has not made yet, as the queue says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopyQueue {
    pub pending: i64,
    pub oldest_queued_at: Option<DateTime<Utc>>,
    /// The most attempts any row has had.
    pub max_attempts: i64,
}

/// What the status says of the copy queue. A queue that does not drain shows in `pending` and
/// the age of its oldest row, and a copy that keeps failing in `max_attempts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CopyBacklog {
    pub pending: i64,
    pub oldest_age_seconds: i64,
    pub max_attempts: i64,
}

/// Everything [`build`] needs, read once.
#[derive(Clone, Debug)]
pub struct StatusInputs {
    pub config_version: String,
    /// The effective settings, without secrets.
    pub settings: Value,
    pub quota_max_gb: i64,
    pub hot_max_gb: Option<i64>,
    pub now: DateTime<Utc>,
    pub sink: SinkHealth,
    pub outbox_depth: i64,
    pub oldest_day: Option<Day>,
    pub newest_day: Option<Day>,
    pub archive_bytes: u64,
    /// The finalized days of the hot window.
    pub finalized_in_window: Vec<Day>,
    /// The partitions of the hot store, or `None` when the store is off.
    pub hot_days: Option<Vec<crate::hot::HotDay>>,
    pub lock: Option<LockSeen>,
    pub bridges: BridgeStatus,
    pub families: Families,
    pub tiers: Tiers,
    pub copies: CopyQueue,
    pub holds: HoldCounts,
    pub retention: PassState,
}

/// What the settings say, for the status.
#[derive(Clone, Debug)]
pub struct StatusSettings {
    pub config_version: String,
    /// The effective settings, without secrets.
    pub settings: Value,
    pub quota_max_gb: i64,
    pub hot_max_gb: Option<i64>,
    /// How many days before today the hot store keeps.
    pub hot_window_days: i64,
    /// The ages of the lifecycle policy, to tell when it is late.
    pub lifecycle: Rules,
}

impl StatusSettings {
    /// The settings of the running trail.
    pub fn of(audit: &push_audit::AuditConfig, trail: &crate::trail::Trail) -> StatusSettings {
        StatusSettings {
            config_version: trail.version.clone(),
            settings: trail.settings.clone(),
            quota_max_gb: audit.quota.max_gb,
            hot_max_gb: audit.hot.max_gb,
            hot_window_days: audit.hot.days,
            lifecycle: Rules::of(audit),
        }
    }
}

/// Reads the sources and builds the status as of `now`.
pub async fn collect(
    sources: &dyn StatusSources,
    settings: &StatusSettings,
    now: DateTime<Utc>,
) -> Result<Status, StatusError> {
    let today = Timestamp(now).day();
    let span = sources.ledger_span(settings.hot_window_days, today).await?;
    let inputs = StatusInputs {
        config_version: settings.config_version.clone(),
        settings: settings.settings.clone(),
        quota_max_gb: settings.quota_max_gb,
        hot_max_gb: settings.hot_max_gb,
        now,
        sink: sources.sink_health().await?,
        outbox_depth: sources.outbox_depth().await?,
        oldest_day: span.oldest_day,
        newest_day: span.newest_day,
        archive_bytes: sources.archive_bytes().await?,
        finalized_in_window: span.finalized_in_window,
        hot_days: sources.hot_days().await?,
        lock: sources.lock(),
        bridges: sources.bridges().await?,
        families: sources.families().await?,
        tiers: sources.tiers(&settings.lifecycle).await?,
        copies: sources.copy_queue().await?,
        holds: sources.holds().await?,
        retention: sources.retention().await?,
    };
    Ok(build(&inputs))
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ArchiveStatus {
    pub bytes: u64,
    pub quota_bytes: u64,
    pub used_percent: f64,
    pub quota_level: QuotaLevel,
    /// The bytes each family takes of the archive, by its share of the uncompressed bytes.
    pub families: BTreeMap<&'static str, u64>,
    /// The bytes of the day objects in each tier. Empty without tiers.
    pub tiers: BTreeMap<&'static str, u64>,
    /// An object is in a warmer tier than the policy says. The data plane cannot read the
    /// policy, so this is a hint.
    pub tiering_lagging: bool,
    /// An object is still there after the policy should have deleted it.
    pub expiry_lagging: bool,
    pub oldest_day: Option<Day>,
    pub newest_day: Option<Day>,
    /// The versions under a legal hold, as far as push-audit knows.
    pub legal_holds: HoldCounts,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct HotStatus {
    pub enabled: bool,
    pub days: usize,
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// The finalized days of the window that the hot store has not loaded.
    pub days_behind: usize,
    pub hot_behind: bool,
    /// The bytes each family takes of the hot store.
    pub families: BTreeMap<&'static str, u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SinkStatus {
    #[serde(flatten)]
    pub health: SinkHealth,
    pub healthy: bool,
    /// The records waiting in the outbox.
    pub outbox_depth: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Status {
    pub config_version: String,
    pub settings: Value,
    pub archive: ArchiveStatus,
    pub hot: HotStatus,
    pub sink: SinkStatus,
    pub immutability: Immutability,
    pub bridges: BridgeStatus,
    pub attachment_copies: CopyBacklog,
    pub retention: PassState,
}

/// Puts the inputs together.
pub fn build(inputs: &StatusInputs) -> Status {
    Status {
        config_version: inputs.config_version.clone(),
        settings: inputs.settings.clone(),
        archive: archive(inputs),
        hot: hot(inputs),
        sink: sink(inputs),
        immutability: immutability(inputs.lock.as_ref()),
        bridges: inputs.bridges.clone(),
        attachment_copies: backlog(inputs),
        retention: inputs.retention,
    }
}

fn backlog(inputs: &StatusInputs) -> CopyBacklog {
    let queue = inputs.copies;
    let age = queue
        .oldest_queued_at
        .map_or(0, |oldest| (inputs.now - oldest).num_seconds().max(0));
    CopyBacklog {
        pending: queue.pending,
        oldest_age_seconds: age,
        max_attempts: queue.max_attempts,
    }
}

fn gib(gigabytes: i64) -> u64 {
    u64::try_from(gigabytes).unwrap_or(0).saturating_mul(GIB)
}

fn archive(inputs: &StatusInputs) -> ArchiveStatus {
    let quota_bytes = gib(inputs.quota_max_gb);
    let used = if quota_bytes == 0 {
        0.0
    } else {
        inputs.archive_bytes as f64 * 100.0 / quota_bytes as f64
    };
    ArchiveStatus {
        bytes: inputs.archive_bytes,
        quota_bytes,
        used_percent: (used * 10.0).round() / 10.0,
        quota_level: quota::level(inputs.archive_bytes, inputs.quota_max_gb),
        families: shares(inputs.archive_bytes, &inputs.families.archive),
        tiers: inputs
            .tiers
            .bytes
            .iter()
            .map(|(tier, bytes)| (tier.as_str(), *bytes))
            .collect(),
        tiering_lagging: inputs.tiers.lag.tiering,
        expiry_lagging: inputs.tiers.lag.expiry,
        oldest_day: inputs.oldest_day,
        newest_day: inputs.newest_day,
        legal_holds: inputs.holds,
    }
}

/// Splits a total of bytes between the families by their share of the sizes.
fn shares(total: u64, sizes: &FamilySizes) -> BTreeMap<&'static str, u64> {
    let sum = u128::from(sizes.total_bytes()).max(1);
    sizes
        .iter()
        .map(|(family, count)| {
            let share = u128::from(total) * u128::from(count.bytes) / sum;
            (family, u64::try_from(share).unwrap_or(u64::MAX))
        })
        .collect()
}

fn hot(inputs: &StatusInputs) -> HotStatus {
    let Some(days) = &inputs.hot_days else {
        return HotStatus {
            enabled: false,
            days: 0,
            bytes: 0,
            max_bytes: None,
            days_behind: 0,
            hot_behind: false,
            families: BTreeMap::new(),
        };
    };
    let loaded = |day: &&Day| {
        days.iter()
            .any(|hot| hot.day == **day && hot.manifest.is_some())
    };
    let days_behind = inputs
        .finalized_in_window
        .iter()
        .filter(|day| !loaded(day))
        .count();
    HotStatus {
        enabled: true,
        days: days.len(),
        bytes: days.iter().map(|day| day.bytes).sum(),
        max_bytes: inputs.hot_max_gb.map(gib),
        days_behind,
        hot_behind: days_behind > 0,
        families: inputs
            .families
            .hot
            .iter()
            .map(|(family, count)| (family, count.bytes))
            .collect(),
    }
}

fn sink(inputs: &StatusInputs) -> SinkStatus {
    let health = inputs.sink;
    let fresh = health.healthy_until.is_some_and(|until| until > inputs.now);
    SinkStatus {
        healthy: fresh && health.outage_since.is_none(),
        health,
        outbox_depth: inputs.outbox_depth,
    }
}

fn immutability(lock: Option<&LockSeen>) -> Immutability {
    match lock {
        Some(seen) if seen.verified => Immutability {
            state: "verified",
            verified_at: Some(seen.at),
            backend: seen.backend.to_string(),
        },
        Some(seen) => Immutability {
            state: "unverified",
            verified_at: None,
            backend: seen.backend.to_string(),
        },
        None => Immutability {
            state: "unverified",
            verified_at: None,
            backend: "unknown".to_string(),
        },
    }
}

#[cfg(test)]
mod tests;
