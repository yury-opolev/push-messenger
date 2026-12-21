//! Dropping days: a day that is marked, a loan that is over, and the month tables that no day
//! uses any more. A dropped day leaves its lines in their month table, unreachable, until the
//! table goes with its last day. A day that comes back is reset by its load before it is marked.

use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use push_audit::record::{Day, Timestamp};
use rand::Rng;

use super::TableHot;
use super::layout::{ACTOR_PREFIX, CONVERSATION_PREFIX, DAYS_PARTITION, Month, day_key, day_table};
use super::state::{LOAN_UNTIL, change, stamp};
use super::store::{ANY, Operation, Outcome};
use crate::hot::HotError;

/// How many times a loan is extended again after another change got in.
const EXTEND_ATTEMPTS: u32 = 8;

/// The longest wait before the first new attempt, doubled each time, with full jitter.
const BACKOFF: Duration = Duration::from_millis(50);

impl TableHot {
    /// The steps that delete a day's entity and its markers.
    async fn drop_steps(&self, day: Day, version: &str) -> Result<Vec<Operation>, HotError> {
        let mut steps = vec![Operation::delete(&day_key(day), version)];
        for marker in self.marker_rows(day).await? {
            steps.push(Operation::delete(&marker.row, ANY));
        }
        Ok(steps)
    }

    pub(super) async fn drop_marked(&self, day: Day) -> Result<(), HotError> {
        if self.marker_rows(day).await?.is_empty() {
            return Err(HotError::Refused("the day has no marker"));
        }
        let steps = self.drop_steps(day, ANY).await?;
        self.store
            .transact(day_table(), DAYS_PARTITION, &steps)
            .await?;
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
        let steps = self.drop_steps(day, &row.etag).await?;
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

    /// Deletes the month tables of past months in which no day is left.
    pub(super) async fn sweep_months(&self) -> Result<(), HotError> {
        let used: HashSet<Month> = self
            .all_day_rows()
            .await?
            .keys()
            .map(|day| Month::of(*day))
            .collect();
        let current = Month::of(Day(Utc::now().date_naive()));
        for prefix in [CONVERSATION_PREFIX, ACTOR_PREFIX] {
            for name in self.store.list_tables(prefix).await? {
                let month = Month::from_table(prefix, &name);
                if month.is_some_and(|month| month < current && !used.contains(&month)) {
                    self.store.delete_table(&name).await?;
                }
            }
        }
        Ok(())
    }
}
