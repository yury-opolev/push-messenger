//! Retention: when records expire, which accounts were deleted, which days the archive may
//! delete, and the legal hold (docs/audit-trail.md, "Retention").
//!
//! One pass of [`RetentionLoop`] merges the deleted accounts, writes the destructions that
//! are not yet in the trail, sets or clears the legal hold, and, unless a hold is on, destroys the
//! keys of expired records whose objects nobody holds and marks the days the archive may delete. It runs hourly.

pub mod expire;
pub mod expired;
pub mod held_months;
pub mod hold;
pub mod holds;
pub mod subjects;

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use push_audit::record::Timestamp;
use push_audit::retention::Policy;
use push_store::Connector;
use tokio_util::sync::CancellationToken;

use crate::archive::{ArchiveError, Stores};
use crate::config::ServiceConfig;
use crate::drain::{Drain, DrainError};
use crate::erasure::KeyError;
use crate::erasure::request::{EraseError, Eraser};
use crate::hot::HotMaintenance;
use crate::sink::{SinkError, TrailStore};
use expire::{Expired, Targets};
use held_months::HeldMonths;
use holds::{HoldBook, HoldCounts};
use subjects::SubjectError;

/// How often a pass runs.
pub const INTERVAL: Duration = Duration::from_secs(3600);

/// When to try again while another process runs a pass.
const BUSY: Duration = Duration::from_secs(60);

/// The most versions one pass sets or clears a hold on.
const SWEEP_LIMIT: usize = 2_000;

/// The advisory lock of a pass: the bytes of `retentio`. Two processes overlap in a rollout, and
/// one may want the hold that the other clears.
pub const PASS_LOCK: i64 = 0x7265_7465_6e74_696f;

/// Why a pass failed. The next one tries again.
#[derive(Debug, thiserror::Error)]
pub enum RetentionError {
    #[error("the messaging database failed: {0}")]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Connect(#[from] DrainError),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error(transparent)]
    Keys(#[from] KeyError),
    #[error(transparent)]
    Erase(#[from] EraseError),
    #[error(transparent)]
    Subjects(#[from] SubjectError),
    #[error("the archive failed: {0}")]
    Sink(#[from] SinkError),
    #[error("the archive cannot hold versions, so it cannot keep a legal hold")]
    NoHolder,
    #[error("a reason for expiry is not a label")]
    Reason,
}

/// What one pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The deleted accounts that were added or moved earlier.
    pub merged: u64,
    pub expired: Expired,
    /// The days the archive may now delete, newly marked.
    pub days_marked: u64,
    /// The versions a hold was set or cleared on.
    pub swept: u64,
    /// Why the archive did not let the pass clear a hold. The rest of the pass ran all the same.
    pub hold_refused: Option<String>,
    /// The holds that are known after the pass.
    pub holds: HoldCounts,
    /// Another process ran a pass, so this one did nothing.
    pub skipped: bool,
}

/// What a pass works on.
#[derive(Clone)]
pub struct RetentionLoop {
    pub policy: Policy,
    pub shard: u32,
    /// The locked archive, for the legal hold.
    pub archive: TrailStore,
    /// Destroys keys and writes their destruction, with `erasure: cryptoShred`.
    pub eraser: Option<Eraser>,
    /// The hot store, to expire the rows of deleted accounts.
    pub hot: Option<Arc<dyn HotMaintenance>>,
}

impl RetentionLoop {
    /// The loop of a running push-audit.
    pub fn of(
        config: &ServiceConfig,
        stores: &Stores,
        hot: Option<Arc<dyn HotMaintenance>>,
        eraser: Option<Eraser>,
    ) -> RetentionLoop {
        RetentionLoop {
            policy: Policy::new(&config.audit.retention),
            shard: 0,
            archive: stores.locked.clone(),
            eraser,
            hot,
        }
    }

    /// One pass at `now`. While another process runs one, it does nothing.
    pub async fn tick(&self, drain: &mut Drain, now: Timestamp) -> Result<Report, RetentionError> {
        let is_free: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(PASS_LOCK)
            .fetch_one(&mut drain.connection)
            .await?;
        if !is_free {
            tracing::info!("another process runs the retention pass");
            return Ok(Report {
                skipped: true,
                ..Report::default()
            });
        }
        let report = self.pass(drain, now).await;
        // After an error the connection may be gone, and the lock with it.
        let freed = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(PASS_LOCK)
            .execute(&mut drain.connection)
            .await;
        let report = report?;
        freed?;
        Ok(report)
    }

    async fn pass(&self, drain: &mut Drain, now: Timestamp) -> Result<Report, RetentionError> {
        let mut report = Report {
            merged: subjects::merge(&mut drain.connection).await?,
            ..Report::default()
        };
        self.record(drain).await?;
        let held = self.policy.legal_hold;
        self.holds(drain, held, &mut report).await?;
        if held {
            return Ok(report);
        }
        let deleted = subjects::all(&mut drain.connection).await?;
        let targets = Targets {
            policy: &self.policy,
            keys: self.eraser.as_ref().map(Eraser::keys),
            hot: self.hot.as_deref(),
        };
        let mut months = HeldMonths::new(&self.archive);
        report.expired = expire::run(&targets, &mut months, &deleted, now).await?;
        self.record(drain).await?;
        report.days_marked = expired::mark(drain, self.shard, &self.policy, now).await?;
        Ok(report)
    }

    /// Sets the holds that are missing, or clears those of push-audit, and counts them all.
    async fn holds(
        &self,
        drain: &mut Drain,
        held: bool,
        report: &mut Report,
    ) -> Result<(), RetentionError> {
        let book = &mut drain.connection;
        let swept = hold::sweep(book, &self.archive, held, SWEEP_LIMIT).await?;
        report.swept = swept.set + swept.cleared;
        report.hold_refused = swept.why;
        report.holds = book.counts().await?;
        Ok(())
    }

    /// Writes the destructions that are not yet in the trail.
    async fn record(&self, drain: &mut Drain) -> Result<(), RetentionError> {
        if let Some(eraser) = &self.eraser {
            eraser.record_pending(&mut drain.connection).await?;
        }
        Ok(())
    }

    /// Runs a pass at once and then each [`INTERVAL`], until `shutdown`. A pass that fails is
    /// logged, and the next one tries again. Each pass asks `connector` for its connection,
    /// so an Entra token is never older than its pass.
    pub async fn run(&self, connector: &Connector, shutdown: &CancellationToken) {
        loop {
            let pause = match self.once(connector).await {
                Ok(true) => INTERVAL,
                Ok(false) => BUSY,
                Err(error) => {
                    tracing::warn!(error = %error, "the retention pass failed; it tries again");
                    INTERVAL
                }
            };
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(pause) => {}
            }
        }
    }

    /// Runs a pass and logs it. Answers `false` when another process runs one.
    async fn once(&self, connector: &Connector) -> Result<bool, RetentionError> {
        let mut drain = Drain::connect(&connector.options()).await?;
        let report = self.tick(&mut drain, Timestamp(Utc::now())).await;
        drain.close().await?;
        let report = report?;
        if report.skipped {
            return Ok(false);
        }
        if let Some(refused) = &report.hold_refused {
            tracing::warn!(
                error = %refused,
                refused = report.holds.refused,
                "legal holds were not cleared; the next pass tries again"
            );
        }
        if report.holds.not_own > 0 {
            tracing::warn!(
                versions = report.holds.not_own,
                "the archive has legal holds that push-audit did not set; it leaves them alone"
            );
        }
        tracing::info!(
            merged = report.merged,
            key_months = report.expired.key_months,
            hot_rows = report.expired.hot_rows,
            days_marked = report.days_marked,
            swept = report.swept,
            "the retention pass is done"
        );
        Ok(true)
    }
}

/// Starts the retention loop on a task of its own, which stops with `shutdown`.
pub fn start(retention: RetentionLoop, connector: Connector, shutdown: &CancellationToken) {
    let stop = shutdown.clone();
    tokio::spawn(async move { retention.run(&connector, &stop).await });
}
