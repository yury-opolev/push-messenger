//! The status of the trail as an admin reads it: settings, sizes against their quotas, the
//! oldest and newest day, the health of the sink, the outbox, the proof of the storage lock
//! and how far the hot store is behind.
//!
//! [`build`] only puts facts together. [`sources::StatusSources`] reads them.

pub mod bridges;
pub mod sources;

use chrono::{DateTime, Utc};
use push_audit::record::{Day, Timestamp};
use serde::Serialize;
use serde_json::Value;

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
    };
    Ok(build(&inputs))
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ArchiveStatus {
    pub bytes: u64,
    pub quota_bytes: u64,
    pub used_percent: f64,
    pub oldest_day: Option<Day>,
    pub newest_day: Option<Day>,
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
        oldest_day: inputs.oldest_day,
        newest_day: inputs.newest_day,
    }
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
