//! Dropping days: a day that is marked, a loan that is over, and the month tables that no day
//! uses any more. A dropped day leaves its lines in their month table, unreachable, until the
//! table goes with its last day. A day that comes back is reset by its load before it is marked.

use std::collections::BTreeSet;
use std::time::Duration;

use chrono::Utc;
use push_audit::record::{Day, Timestamp};
use rand::Rng;

use super::TableHot;
use super::days::between as days_between;
use super::layout::{
    ACTOR_PREFIX, CONVERSATION_PREFIX, DAYS_PARTITION, Month, day_key, day_table, month_tables,
    parse_tombstone,
};
use super::state::{DayRow, LOAN_UNTIL, change, stamp, tombstone};
use super::store::{ANY, MAX_OPERATIONS, Operation, Outcome};
use crate::hot::HotError;

/// How many times a loan is extended again after another change got in.
const EXTEND_ATTEMPTS: u32 = 8;

/// The longest wait before the first new attempt, doubled each time, with full jitter.
const BACKOFF: Duration = Duration::from_millis(50);

impl TableHot {
    /// The steps that delete a day's entity and its markers, and keep its generation in a
    /// tombstone so that the day never reuses it.
    async fn drop_steps(&self, row: &DayRow, version: &str) -> Result<Vec<Operation>, HotError> {
        let mut steps = vec![Operation::delete(&day_key(row.day), version)];
        for marker in self.marker_rows(row.day).await? {
            steps.push(Operation::delete(&marker.row, ANY));
        }
        steps.push(Operation::InsertOrReplace(tombstone(
            row.day,
            row.generation,
        )));
        Ok(steps)
    }

    pub(super) async fn drop_marked(&self, day: Day) -> Result<(), HotError> {
        let row = self.day_row(day).await?;
        let row = row.ok_or(HotError::Refused("the day has no marker"))?;
        if self.marker_rows(day).await?.is_empty() {
            return Err(HotError::Refused("the day has no marker"));
        }
        let steps = self.drop_steps(&row, ANY).await?;
        let outcome = self
            .store
            .transact(day_table(), DAYS_PARTITION, &steps)
            .await?;
        if !matches!(outcome, Outcome::Done(_)) {
            return Err(HotError::Refused("the day changed while it was dropped"));
        }
        self.sweep_months().await
    }
    /// Drops a loan whose end passed, only if no one changed the day since it was read.
    pub(super) async fn drop_loan(&self, day: Day) -> Result<bool, HotError> {
        let Some(row) = self.day_row(day).await? else {
            return Ok(false);
        };
        let over = row.loan_until.is_some_and(|until| until.0 <= Utc::now());
        if !over {
            return Ok(false);
        }
        let steps = self.drop_steps(&row, &row.etag).await?;
        let outcome = self
            .store
            .transact(day_table(), DAYS_PARTITION, &steps)
            .await?;
        if !matches!(outcome, Outcome::Done(_)) {
            return Ok(false);
        }
        self.sweep_months().await?;
        Ok(true)
    }

    /// Moves the end of a loan later. Another change to the day is met with a new attempt.
    pub(super) async fn extend(
        &self,
        day: Day,
        until: Timestamp,
    ) -> Result<Option<Timestamp>, HotError> {
        for attempt in 0..EXTEND_ATTEMPTS {
            let Some(row) = self.day_row(day).await? else {
                return Ok(None);
            };
            let Some(current) = row.loan_until else {
                return Ok(None);
            };
            if current >= until {
                return Ok(Some(current));
            }
            let entity = change(day).with(LOAN_UNTIL, stamp(until.0));
            let step = Operation::merge(entity, &row.etag);
            match self
                .store
                .transact(day_table(), DAYS_PARTITION, &[step])
                .await?
            {
                Outcome::Done(_) => return Ok(Some(until)),
                Outcome::PreconditionFailed => {
                    let limit = BACKOFF * 2u32.pow(attempt);
                    let wait = rand::rng().random_range(Duration::ZERO..=limit);
                    tokio::time::sleep(wait).await;
                }
                _ => return Ok(None),
            }
        }
        Err(HotError::Refused("the loan kept changing"))
    }

    /// Whether any day of the month has an entity: a day that is loaded, loading or leased.
    async fn month_in_use(&self, month: Month) -> Result<bool, HotError> {
        let (first, last) = month.days();
        Ok(!self.day_rows(first, last).await?.is_empty())
    }

    /// Deletes the month tables of past months in which no day is left. Each month is checked
    /// again right before its tables go, so a day that began to load meanwhile keeps them.
    pub(super) async fn sweep_months(&self) -> Result<(), HotError> {
        let current = Month::of(Day(Utc::now().date_naive()));
        let mut months = BTreeSet::new();
        for prefix in [CONVERSATION_PREFIX, ACTOR_PREFIX] {
            let names = self.store.list_tables(prefix).await?;
            months.extend(
                names
                    .iter()
                    .filter_map(|name| Month::from_table(prefix, name)),
            );
        }
        for month in months.into_iter().filter(|month| *month < current) {
            if self.month_in_use(month).await? {
                continue;
            }
            for table in month_tables(month) {
                self.store.delete_table(&table).await?;
            }
            self.clear_tombstones(month).await?;
        }
        Ok(())
    }

    /// Deletes the tombstones of a month whose tables are gone: nothing is left to hide.
    async fn clear_tombstones(&self, month: Month) -> Result<(), HotError> {
        let (first, last) = month.days();
        let found = self
            .store
            .query(day_table(), &days_between(first, last))
            .await?;
        let rows: Vec<String> = found
            .iter()
            .filter(|entity| parse_tombstone(&entity.row).is_some())
            .map(|entity| entity.row.clone())
            .collect();
        for chunk in rows.chunks(MAX_OPERATIONS) {
            let steps: Vec<Operation> = chunk
                .iter()
                .map(|row| Operation::delete(row, ANY))
                .collect();
            self.store
                .transact(day_table(), DAYS_PARTITION, &steps)
                .await?;
        }
        Ok(())
    }
}
