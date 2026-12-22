//! The day entity: a day's generation, its lease, its loan and its size. It lives in the
//! partition of the days, next to the markers of the day's shards.

use chrono::{DateTime, SecondsFormat, Utc};
use push_audit::record::{Day, Timestamp};

use super::layout::{DAYS_PARTITION, day_key, parse_day, parse_tombstone, tombstone_key};
use super::store::Entity;

/// The generation of the lines that count. A reset starts the next one.
pub const GENERATION: &str = "Generation";
/// The holder of the lease, or empty.
pub const OWNER: &str = "LeaseOwner";
pub const LEASE_UNTIL: &str = "LeaseUntil";
/// The end of the loan, or empty for a day that is not a loan.
pub const LOAN_UNTIL: &str = "RehydratedUntil";
/// The bytes of the day's lines, set when the day is marked.
pub const BYTES: &str = "Bytes";

/// A time as the entities keep it: a text that sorts like the time.
pub fn stamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn instant(text: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text.filter(|text| !text.is_empty())?)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// The day entity as it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DayRow {
    pub day: Day,
    pub generation: u32,
    pub etag: String,
    pub owner: Option<String>,
    pub lease_until: Option<DateTime<Utc>>,
    pub loan_until: Option<Timestamp>,
    pub bytes: u64,
}

impl DayRow {
    /// Reads a day entity. `None` for an entity that is not one, such as a marker.
    pub fn parse(entity: &Entity) -> Option<DayRow> {
        let day = parse_day(&entity.row)?;
        let owner = entity.text(OWNER).filter(|owner| !owner.is_empty());
        Some(DayRow {
            day,
            generation: u32::try_from(entity.number(GENERATION)?).ok()?,
            etag: entity.etag.clone()?,
            owner: owner.map(str::to_string),
            lease_until: instant(entity.text(LEASE_UNTIL)),
            loan_until: instant(entity.text(LOAN_UNTIL)).map(Timestamp),
            bytes: entity
                .number(BYTES)
                .and_then(|bytes| u64::try_from(bytes).ok())
                .unwrap_or(0),
        })
    }

    /// Whether someone holds the lease at `now`.
    pub fn leased(&self, now: DateTime<Utc>) -> bool {
        self.owner.is_some() && self.lease_until.is_some_and(|until| until > now)
    }
}

/// The entity of a day that has none yet: no lease and no loan, in a generation no earlier
/// load of the day used.
pub fn new_day(day: Day, generation: u32) -> Entity {
    Entity::new(DAYS_PARTITION, day_key(day))
        .with(GENERATION, generation.to_string())
        .with(BYTES, "0")
        .with(OWNER, "")
        .with(LEASE_UNTIL, "")
        .with(LOAN_UNTIL, "")
}

/// The tombstone of a dropped day, which keeps its last generation.
pub fn tombstone(day: Day, generation: u32) -> Entity {
    Entity::new(DAYS_PARTITION, tombstone_key(day)).with(GENERATION, generation.to_string())
}

/// The day and the generation a tombstone keeps.
pub fn read_tombstone(entity: &Entity) -> Option<(Day, u32)> {
    let generation = u32::try_from(entity.number(GENERATION)?).ok()?;
    Some((parse_tombstone(&entity.row)?, generation))
}

/// The generation a day starts in: after the last one it had before it was dropped.
pub fn next_generation(tombstone: Option<u32>) -> u32 {
    tombstone.map_or(0, |last| last + 1)
}

/// The properties a change of the day entity sets, as a merge of the day's keys.
pub fn change(day: Day) -> Entity {
    Entity::new(DAYS_PARTITION, day_key(day))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(entity: Entity) -> Option<DayRow> {
        DayRow::parse(&Entity {
            etag: Some("W/\"1\"".into()),
            ..entity
        })
    }

    #[test]
    fn a_new_day_reads_back_without_a_lease_or_a_loan() {
        let day: Day = "2026-12-20".parse().unwrap();

        let row = read(new_day(day, 0)).unwrap();

        assert_eq!((row.day, row.generation, row.bytes), (day, 0, 0));
        assert_eq!(
            (row.owner.clone(), row.lease_until, row.loan_until),
            (None, None, None)
        );
        assert!(!row.leased(Utc::now()));
    }

    #[test]
    fn a_lease_counts_until_its_time_is_over() {
        let day: Day = "2026-12-20".parse().unwrap();
        let now = Utc::now();
        let until = now + chrono::Duration::seconds(60);
        let held = new_day(day, 0)
            .with(OWNER, "me")
            .with(LEASE_UNTIL, stamp(until));

        let row = read(held).unwrap();

        assert!(row.leased(now));
        assert!(!row.leased(until + chrono::Duration::seconds(1)));
        assert_eq!(row.lease_until.map(stamp), Some(stamp(until)));
    }

    #[test]
    fn a_marker_or_an_entity_without_a_version_is_not_a_day() {
        let day: Day = "2026-12-20".parse().unwrap();
        let marker = Entity::new(DAYS_PARTITION, "20261220_0000000000").with(GENERATION, "0");

        assert!(read(marker).is_none());
        assert!(DayRow::parse(&new_day(day, 0)).is_none());
    }
}
