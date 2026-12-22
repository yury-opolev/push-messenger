//! The load action: finalized days come back from the archive into the hot store for a time.
//!
//! A load reads the ledger and the hot store, plans which days to load and checks the plan
//! against the size cap, all before anything is inserted. It queues the access record next, so
//! a load that cannot be recorded loads nothing. Each day then loads from its verified manifest
//! and is marked as a loan, which the keeper drops when its time is over. A load that failed
//! half-way leaves a day without a marker: run the same load again.

use std::collections::BTreeMap;

use chrono::{Duration, Utc};
use push_audit::record::trail::AccessAction;
use push_audit::record::{Day, Timestamp};

use super::actions::{ActionError, ExtendedReport, LoadDone, LoadedReport};
use super::request::LoadInput;
use super::service::{TrailAdmin, unavailable};
use crate::access::{AccessEntry, AdminActor, access_filter, security_line};
use crate::archive::ledger::{FinalizedDay, Ledger};
use crate::archive::read_ledger::ReadLedger;
use crate::export::plan::DayRange;
use crate::hot::HotDay;
use crate::hot::load::load_until;
use crate::hot::rehydrate::{DayFact, Held, LoadPlan, plan_load};

/// How much a load may bring back, and for how long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rehydrate {
    pub max_bytes: u64,
    pub ttl: Duration,
    /// The days before today that the keeper keeps: `audit.hot.days`.
    pub window_days: i64,
}

impl Rehydrate {
    /// The limits of `audit.hot.rehydrateMaxGb` and `audit.hot.rehydrateTtlDays`.
    pub fn of(hot: &push_audit::Hot) -> Rehydrate {
        let gigabytes = u64::try_from(hot.rehydrate_max_gb).unwrap_or(0);
        Rehydrate {
            max_bytes: gigabytes.saturating_mul(1 << 30),
            ttl: Duration::days(hot.rehydrate_ttl_days),
            window_days: hot.days,
        }
    }
}

/// What the ledger and the hot store say about the requested days.
struct Found {
    facts: Vec<DayFact>,
    recorded: BTreeMap<Day, FinalizedDay>,
    /// What the loans that are held already take.
    loaned_bytes: u64,
}

/// How the hot store holds `day` of the ledger's `recorded` manifest.
fn held_state(held: &BTreeMap<Day, HotDay>, day: Day, recorded: Option<&FinalizedDay>) -> Held {
    let hot = held.get(&day);
    let same = recorded
        .is_some_and(|recorded| hot.is_some_and(|hot| hot.manifest == Some(recorded.manifest)));
    match hot {
        Some(hot) if same && hot.rehydrated_until.is_some() => Held::Loan,
        Some(_) if same => Held::Window,
        _ => Held::No,
    }
}

impl TrailAdmin {
    pub(super) async fn load_days(
        &self,
        actor: &AdminActor,
        input: LoadInput,
    ) -> Result<LoadDone, ActionError> {
        let _permit = self.permits.try_acquire().map_err(|_| ActionError::Busy)?;
        let rehydrate = self.rehydrate.ok_or(ActionError::HotOff)?;
        let mut ledger = ReadLedger::connect(&self.connector.options())
            .await
            .map_err(unavailable)?;
        let found = self
            .found(&mut ledger, input.range, rehydrate.window_days)
            .await;
        let _ = ledger.close().await;
        let found = found?;
        let plan = plan_load(&found.facts, found.loaned_bytes, rehydrate.max_bytes)?;
        let entry = AccessEntry {
            actor: actor.clone(),
            action: AccessAction::Load,
            filter: Some(access_filter(input.range, input.conversation, input.actor)),
            records: None,
            target: None,
            export_id: None,
        };
        self.access.record(&entry).await.map_err(unavailable)?;
        security_line(&entry);
        let expires_at = Timestamp(Utc::now() + rehydrate.ttl);
        self.load_planned(plan, found.recorded, expires_at).await
    }

    async fn found(
        &self,
        ledger: &mut dyn Ledger,
        range: DayRange,
        window_days: i64,
    ) -> Result<Found, ActionError> {
        let held: BTreeMap<Day, HotDay> = self
            .hot
            .maintenance()
            .days()
            .await
            .map_err(unavailable)?
            .into_iter()
            .map(|hot| (hot.day, hot))
            .collect();
        let loaned_bytes = held
            .values()
            .filter(|hot| hot.rehydrated_until.is_some())
            .map(|hot| hot.bytes)
            .sum();
        let oldest_kept = Day(today().0 - Duration::days(window_days));
        let mut found = Found {
            facts: Vec::new(),
            recorded: BTreeMap::new(),
            loaned_bytes,
        };
        for day in range.days() {
            let recorded = ledger
                .finalized_day(self.shard, day)
                .await
                .map_err(unavailable)?;
            let state = held_state(&held, day, recorded.as_ref());
            let archive_bytes = match &recorded {
                Some(_) if state == Held::No => self.archive_bytes(day).await?,
                _ => 0,
            };
            found.facts.push(DayFact {
                day,
                finalized: recorded.is_some(),
                held: state,
                window: day >= oldest_kept,
                archive_bytes,
            });
            found
                .recorded
                .extend(recorded.map(|recorded| (day, recorded)));
        }
        Ok(found)
    }

    async fn archive_bytes(&self, day: Day) -> Result<u64, ActionError> {
        let prefix = format!("days/{}/{day}", self.shard);
        self.stores
            .locked
            .total_size(&prefix)
            .await
            .map_err(unavailable)
    }

    async fn load_planned(
        &self,
        plan: LoadPlan,
        mut recorded: BTreeMap<Day, FinalizedDay>,
        expires_at: Timestamp,
    ) -> Result<LoadDone, ActionError> {
        let mut done = LoadDone {
            loaded: Vec::new(),
            extended: Vec::new(),
            skipped: plan.skipped,
            busy: Vec::new(),
            expires_at,
        };
        let maintenance = self.hot.maintenance();
        for day in plan.extend {
            let end = maintenance
                .extend_loan(day, expires_at)
                .await
                .map_err(unavailable)?;
            match end {
                Some(expires_at) => done.extended.push(ExtendedReport { day, expires_at }),
                None => done.busy.push(day),
            }
        }
        for planned in plan.load {
            let Some(day_record) = recorded.remove(&planned.day) else {
                continue;
            };
            let until = planned.loan.then_some(expires_at);
            let loaded = load_until(&self.stores, &day_record, &self.hot, until)
                .await
                .map_err(unavailable)?;
            match loaded {
                Some(records) => done.loaded.push(LoadedReport {
                    day: planned.day,
                    records,
                    expires_at: until,
                }),
                None => done.busy.push(planned.day),
            }
        }
        Ok(done)
    }
}

fn today() -> Day {
    Timestamp(Utc::now()).day()
}
