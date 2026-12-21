//! The keeper of the hot store: it makes partitions, loads finalized days and prunes old ones.
//!
//! It runs beside the drain on a connection of its own, so a slow load never delays the
//! heartbeat, and a failure only leaves the hot store behind: the archive is the record.
//! A day is pruned only when it is over, the ledger records it as finalized, and the hot
//! store holds it from that very manifest. So the hot store never has a hole where the
//! archive could not fill it again.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Days;
use push_audit::Hash;
use push_audit::record::{Day, Timestamp};
use push_store::Connector;
use sqlx::postgres::PgConnectOptions;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::load::load_day;
use super::{Hot, HotDay, HotError};
use crate::archive::Stores;
use crate::archive::ledger::Ledger;
use crate::drain::Drain;

/// How many days ahead partitions exist.
const DAYS_AHEAD: u64 = 7;

/// How long the hot store keeps days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Days before today that stay.
    pub days: i64,
    /// The most bytes all days may take.
    pub max_bytes: Option<u64>,
}

/// The days to drop, oldest first. A day is due when it is older than `limits.days` or while
/// the days take more than `limits.max_bytes`. A due day goes only when it is before `today`
/// and both the ledger and the hot store hold the same manifest for it. The first due day that
/// cannot go ends the plan, so no hole opens behind it. A loan (a day loaded back on request)
/// is not part of the window: it is not counted, and it never ends the plan. See [`expired_loans`].
pub fn prune_plan(
    days: &[HotDay],
    today: Day,
    limits: Limits,
    finalized: &dyn Fn(Day) -> Option<Hash>,
) -> Vec<Day> {
    let oldest_kept = back(today, limits.days);
    let window = || days.iter().filter(|hot| hot.rehydrated_until.is_none());
    let mut remaining: u64 = window().map(|day| day.bytes).sum();
    let mut plan = Vec::new();
    for hot in window() {
        let too_old = hot.day < oldest_kept;
        let too_big = limits.max_bytes.is_some_and(|most| remaining > most);
        if !too_old && !too_big {
            break;
        }
        let recorded = finalized(hot.day);
        if hot.day >= today || recorded.is_none() || recorded != hot.manifest {
            tracing::warn!(day = %hot.day, "an old hot day is kept: it is not safe in the archive");
            break;
        }
        remaining = remaining.saturating_sub(hot.bytes);
        plan.push(hot.day);
    }
    plan
}

/// The loans whose time is over at `now`, oldest first.
pub fn expired_loans(days: &[HotDay], now: Timestamp) -> Vec<Day> {
    days.iter()
        .filter(|hot| hot.rehydrated_until.is_some_and(|until| until <= now))
        .map(|hot| hot.day)
        .collect()
}

fn back(day: Day, days: i64) -> Day {
    let days = Days::new(u64::try_from(days).unwrap_or(0));
    Day(day.0.checked_sub_days(days).unwrap_or(day.0))
}

fn ahead(day: Day) -> Day {
    Day(day
        .0
        .checked_add_days(Days::new(DAYS_AHEAD))
        .unwrap_or(day.0))
}

#[derive(Clone)]
pub struct Keeper {
    hot: Hot,
    limits: Limits,
    interval: Duration,
    shard: u32,
}

impl Keeper {
    pub fn new(hot: Hot, limits: Limits, interval: Duration, shard: u32) -> Keeper {
        Keeper {
            hot,
            limits,
            interval,
            shard,
        }
    }

    pub fn hot(&self) -> &Hot {
        &self.hot
    }

    /// One pass at `today`: partitions for the days kept and a week ahead, every finalized
    /// day in the window that is not loaded yet, then the prune.
    pub async fn tick(
        &self,
        ledger: &mut dyn Ledger,
        stores: &Stores,
        today: Day,
    ) -> Result<(), HotError> {
        let from = self.window_start(ledger, today).await?;
        let maintenance = self.hot.maintenance();
        maintenance.ensure_days(from, ahead(today)).await?;
        self.load_missing(ledger, stores, from, today).await?;
        self.prune(ledger, today).await
    }

    /// The first day to keep partitions and loads for: the days kept, but not before the
    /// chain started, and with a size limit not before the oldest day loaded already, which
    /// the size limit would only drop again.
    async fn window_start(&self, ledger: &mut dyn Ledger, today: Day) -> Result<Day, HotError> {
        let oldest = back(today, self.limits.days);
        let started = ledger.chain_start(self.shard).await?.map(|start| start.day);
        let mut from = started.map_or(today, |started| started.max(oldest));
        if self.limits.max_bytes.is_some() {
            let held = self.hot.maintenance().days().await?;
            let loaded = held
                .iter()
                .find(|hot| hot.manifest.is_some() && hot.rehydrated_until.is_none());
            from = loaded.map_or(from, |loaded| from.max(loaded.day));
        }
        Ok(from)
    }

    async fn load_missing(
        &self,
        ledger: &mut dyn Ledger,
        stores: &Stores,
        from: Day,
        today: Day,
    ) -> Result<(), HotError> {
        let held: BTreeMap<Day, Option<Hash>> = self
            .hot
            .maintenance()
            .days()
            .await?
            .into_iter()
            .map(|hot| (hot.day, hot.manifest))
            .collect();
        let mut next = Some(from);
        while let Some(day) = next.filter(|day| *day < today) {
            next = day.next();
            let Some(recorded) = ledger.finalized_day(self.shard, day).await? else {
                continue;
            };
            if held.get(&day) == Some(&Some(recorded.manifest)) {
                continue;
            }
            match load_day(stores, &recorded, &self.hot).await? {
                Some(records) => {
                    tracing::info!(day = %day, records, "a day was loaded into the hot store");
                }
                None => tracing::info!(day = %day, "another loader holds the day"),
            }
        }
        Ok(())
    }

    async fn prune(&self, ledger: &mut dyn Ledger, today: Day) -> Result<(), HotError> {
        let maintenance = self.hot.maintenance();
        let days = maintenance.days().await?;
        let mut finalized = BTreeMap::new();
        let window = days.iter().filter(|hot| hot.rehydrated_until.is_none());
        for hot in window.filter(|hot| hot.day < today) {
            if let Some(recorded) = ledger.finalized_day(self.shard, hot.day).await? {
                finalized.insert(hot.day, recorded.manifest);
            }
        }
        let plan = prune_plan(&days, today, self.limits, &|day| {
            finalized.get(&day).copied()
        });
        for day in &plan {
            maintenance.drop_day(*day).await?;
            tracing::info!(hot_pruned_day = %day, "a day was pruned from the hot store");
        }
        for day in expired_loans(&days, Timestamp(chrono::Utc::now())) {
            if maintenance.drop_expired_loan(day).await? {
                tracing::info!(hot_expired_day = %day, "a loaded day was dropped: its time is over");
            }
        }
        let bytes: u64 = days.iter().map(|hot| hot.bytes).sum();
        let oldest = days.first().map(|hot| hot.day.to_string());
        tracing::info!(hot_bytes = bytes, hot_oldest_day = oldest, "the hot store");
        Ok(())
    }

    /// Makes the partitions of the days ahead, so the first batches have a place to go, then
    /// starts the keeper on a task of its own, with a connection of its own. It stops when the
    /// returned guard is dropped.
    pub async fn start(&self, connector: Connector, stores: Stores) -> Keeping {
        let today = Timestamp(chrono::Utc::now()).day();
        if let Err(error) = self
            .hot
            .maintenance()
            .ensure_days(today, ahead(today))
            .await
        {
            tracing::warn!(hot_behind = true, error = %error, "the hot store has no partitions");
        }
        let (stop, wake) = (CancellationToken::new(), Arc::new(Notify::new()));
        let keeper = self.clone();
        let (task_stop, task_wake) = (stop.clone(), wake.clone());
        let task = tokio::spawn(async move {
            let options = || connector.options();
            keeper.run(&options, &stores, &task_wake, &task_stop).await
        });
        Keeping { stop, wake, task }
    }

    /// Runs a pass now, and again after `wake` or each interval, until `stop`. A pass that
    /// fails is reported, and the next one tries again. Each pass asks `options` for its
    /// connection, so an Entra token is never older than its pass.
    pub async fn run(
        &self,
        options: &(dyn Fn() -> PgConnectOptions + Sync),
        stores: &Stores,
        wake: &Notify,
        stop: &CancellationToken,
    ) {
        loop {
            if let Err(error) = self.once(options, stores).await {
                tracing::warn!(
                    hot_behind = true,
                    error = format!("{error:#}"),
                    "the hot store is behind"
                );
            }
            tokio::select! {
                () = stop.cancelled() => return,
                () = wake.notified() => {}
                () = tokio::time::sleep(self.interval) => {}
            }
        }
    }

    async fn once(
        &self,
        options: &(dyn Fn() -> PgConnectOptions + Sync),
        stores: &Stores,
    ) -> anyhow::Result<()> {
        let mut drain = Drain::connect(&options()).await?;
        let today = Timestamp(chrono::Utc::now()).day();
        let ticked = self.tick(&mut drain, stores, today).await;
        drain.close().await?;
        Ok(ticked?)
    }
}

/// A running keeper. Dropping it stops the keeper, also in the middle of a load, so a keeper
/// of an ended session never runs beside the next one.
pub struct Keeping {
    stop: CancellationToken,
    wake: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Keeping {
    /// Asks the keeper for a pass now, as after a day roll.
    pub fn wake(&self) {
        self.wake.notify_one();
    }
}

impl Drop for Keeping {
    fn drop(&mut self) {
        self.stop.cancel();
        self.task.abort();
    }
}

#[cfg(test)]
mod tests;
