//! The day entities and their markers: making days, listing them, resetting one for a load,
//! and marking it loaded.

use std::collections::{BTreeMap, BTreeSet};

use push_audit::Hash;
use push_audit::record::{Day, Timestamp};

use super::TableHot;
use super::layout::{
    DAYS_PARTITION, Month, day_key, day_table, marker_key, month_tables, parse_day, parse_marker,
    tombstone_key,
};
use super::state::{
    BYTES, DayRow, GENERATION, LOAN_UNTIL, change, new_day, next_generation, read_tombstone, stamp,
};
use super::store::{Entity, Filter, Operation, TableError};
use crate::hot::{HotDay, HotError, LoadedDay};

/// The entities of the days from `from` to `to`, with their markers and tombstones.
pub(super) fn between(from: Day, to: Day) -> Filter {
    Filter::new()
        .partition_eq(DAYS_PARTITION)
        .row_range(&day_key(from), &format!("{}~~", day_key(to)))
}

fn manifest_of(entity: &Entity) -> Result<Hash, HotError> {
    let text = entity.text("Manifest").unwrap_or_default();
    text.parse::<Hash>()
        .map_err(|error| HotError::Unreadable(error.to_string()))
}

fn number<T: TryFrom<i64>>(entity: &Entity, name: &str) -> Result<T, HotError> {
    let value = entity
        .number(name)
        .and_then(|value| T::try_from(value).ok());
    value.ok_or_else(|| HotError::Unreadable(format!("{name} is not a number")))
}

impl TableHot {
    pub(super) async fn day_row(&self, day: Day) -> Result<Option<DayRow>, HotError> {
        let entity = self
            .store
            .get(day_table(), DAYS_PARTITION, &day_key(day))
            .await?;
        Ok(entity.as_ref().and_then(DayRow::parse))
    }

    /// The generation a day starts in: the one after its tombstone, or 0.
    async fn fresh_generation(&self, day: Day) -> Result<u32, HotError> {
        let key = tombstone_key(day);
        let tombstone = self.store.get(day_table(), DAYS_PARTITION, &key).await?;
        Ok(next_generation(
            tombstone
                .as_ref()
                .and_then(read_tombstone)
                .map(|(_, last)| last),
        ))
    }

    /// The day entity, made when it is not there.
    pub(super) async fn ensure_day(&self, day: Day) -> Result<DayRow, HotError> {
        if let Some(row) = self.day_row(day).await? {
            return Ok(row);
        }
        let generation = self.fresh_generation(day).await?;
        self.insert_all(day_table(), DAYS_PARTITION, vec![new_day(day, generation)])
            .await?;
        let made = self.day_row(day).await?;
        made.ok_or(HotError::Tables(TableError::Malformed(
            "a day entity is not there after it was made".into(),
        )))
    }

    /// The day entities from `from` to `to`, by day.
    pub(super) async fn day_rows(
        &self,
        from: Day,
        to: Day,
    ) -> Result<BTreeMap<Day, DayRow>, HotError> {
        let found = self.store.query(day_table(), &between(from, to)).await?;
        let rows = found.iter().filter_map(DayRow::parse);
        Ok(rows.map(|row| (row.day, row)).collect())
    }

    /// Every day entity, by day.
    pub(super) async fn all_day_rows(&self) -> Result<BTreeMap<Day, DayRow>, HotError> {
        let filter = Filter::new().partition_eq(DAYS_PARTITION);
        let found = self.store.query(day_table(), &filter).await?;
        Ok(found
            .iter()
            .filter_map(DayRow::parse)
            .map(|row| (row.day, row))
            .collect())
    }

    /// The marker entities of a day, one for each shard that was loaded.
    pub(super) async fn marker_rows(&self, day: Day) -> Result<Vec<Entity>, HotError> {
        let key = day_key(day);
        let filter = Filter::new()
            .partition_eq(DAYS_PARTITION)
            .row_range(&format!("{key}_"), &format!("{key}`"));
        Ok(self.store.query(day_table(), &filter).await?)
    }

    pub(super) async fn ensure_range(&self, from: Day, to: Day) -> Result<(), HotError> {
        self.store.create_table(day_table()).await?;
        let mut months = BTreeSet::new();
        let mut missing = Vec::new();
        let found = self.store.query(day_table(), &between(from, to)).await?;
        let held: BTreeMap<Day, DayRow> = found
            .iter()
            .filter_map(DayRow::parse)
            .map(|row| (row.day, row))
            .collect();
        let last: BTreeMap<Day, u32> = found.iter().filter_map(read_tombstone).collect();
        let mut next = Some(from);
        while let Some(day) = next.filter(|day| *day <= to) {
            months.insert(Month::of(day));
            if !held.contains_key(&day) {
                missing.push(new_day(day, next_generation(last.get(&day).copied())));
            }
            next = day.next();
        }
        for table in months.into_iter().flat_map(month_tables) {
            self.store.create_table(&table).await?;
        }
        self.insert_all(day_table(), DAYS_PARTITION, missing).await
    }

    pub(super) async fn list_days(&self) -> Result<Vec<HotDay>, HotError> {
        let filter = Filter::new().partition_eq(DAYS_PARTITION);
        let found = self.store.query(day_table(), &filter).await?;
        let mut days: BTreeMap<Day, HotDay> = BTreeMap::new();
        for entity in &found {
            if let Some(row) = DayRow::parse(entity) {
                days.insert(
                    row.day,
                    HotDay {
                        day: row.day,
                        bytes: row.bytes,
                        manifest: None,
                        rehydrated_until: row.loan_until,
                    },
                );
            } else if let Some((key, _)) = parse_marker(&entity.row) {
                let held = parse_day(key).and_then(|day| days.get_mut(&day));
                if let Some(day) = held.filter(|day| day.manifest.is_none()) {
                    day.manifest = Some(manifest_of(entity)?);
                }
            }
        }
        Ok(days.into_values().collect())
    }

    pub(super) async fn marked_days(&self, from: Day, to: Day) -> Result<Vec<LoadedDay>, HotError> {
        let found = self.store.query(day_table(), &between(from, to)).await?;
        let loans: BTreeMap<Day, Option<Timestamp>> = found
            .iter()
            .filter_map(DayRow::parse)
            .map(|row| (row.day, row.loan_until))
            .collect();
        let mut days = Vec::new();
        for entity in &found {
            let Some((key, shard)) = parse_marker(&entity.row) else {
                continue;
            };
            let Some(day) = parse_day(key).filter(|day| *day >= from && *day <= to) else {
                continue;
            };
            days.push(LoadedDay {
                day,
                shard,
                manifest: manifest_of(entity)?,
                records: number(entity, "Records")?,
                rehydrated_until: loans.get(&day).copied().flatten(),
            });
        }
        Ok(days)
    }

    /// Starts the next generation of a day and drops its markers. The lines of the old
    /// generation stop counting at once.
    pub(super) async fn reset(&self, day: Day) -> Result<(), HotError> {
        let lease = self.lease_of(day)?;
        let row = self.day_row(day).await?.ok_or(HotError::NotLocked(day))?;
        let markers = self.marker_rows(day).await?;
        let next = row.generation + 1;
        lease
            .change(|etag| {
                let entity = change(day)
                    .with(GENERATION, next.to_string())
                    .with(BYTES, "0")
                    .with(LOAN_UNTIL, "");
                let mut steps = vec![Operation::merge(entity, etag)];
                steps.extend(
                    markers
                        .iter()
                        .map(|marker| Operation::delete(&marker.row, "*")),
                );
                steps
            })
            .await
    }

    /// Marks the day loaded, with the size its lines have now, in one step with the lease.
    pub(super) async fn mark_day(&self, loaded: &LoadedDay) -> Result<(), HotError> {
        let lease = self.lease_of(loaded.day)?;
        let row = self
            .day_row(loaded.day)
            .await?
            .ok_or(HotError::NotLocked(loaded.day))?;
        let sizes = self.line_sizes(loaded.day, row.generation).await?;
        if (sizes.len() as u64) < loaded.records {
            return Err(HotError::Refused(
                "lines of the day are missing: its month table went",
            ));
        }
        let bytes: u64 = sizes.iter().map(|(_, size)| size).sum();
        let until = loaded
            .rehydrated_until
            .map(|until| stamp(until.0))
            .unwrap_or_default();
        let marker = Entity::new(DAYS_PARTITION, marker_key(loaded.day, loaded.shard))
            .with("Manifest", loaded.manifest.to_string())
            .with("Records", loaded.records.to_string());
        lease
            .change(|etag| {
                let entity = change(loaded.day)
                    .with(BYTES, bytes.to_string())
                    .with(LOAN_UNTIL, until.clone());
                vec![
                    Operation::merge(entity, etag),
                    Operation::InsertOrReplace(marker.clone()),
                ]
            })
            .await
    }
}
