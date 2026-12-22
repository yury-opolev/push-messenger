//! The names and keys of the hot store's tables. Every key sorts the way the lines are read:
//! by day, then generation, then shard and sequence number. Nothing else builds a key.

use chrono::Datelike;
use push_audit::record::Day;
use uuid::Uuid;

use crate::hot::query::ActorRole;

/// The partition of the day entities and their markers.
pub const DAYS_PARTITION: &str = "days";

/// The conversation key of the lines that belong to no conversation.
const NONE: &str = "none";

/// The prefix of the month tables of lines by conversation.
pub const CONVERSATION_PREFIX: &str = "pushauditc";

/// The prefix of the month tables of the index by actor.
pub const ACTOR_PREFIX: &str = "pushaudita";

/// The table of the day entities.
pub fn day_table() -> &'static str {
    "pushauditdays"
}

/// A calendar month: the unit of the tables that hold lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    year: i32,
    month: u32,
}

impl Month {
    pub fn of(day: Day) -> Month {
        Month {
            year: day.0.year(),
            month: day.0.month(),
        }
    }

    /// The first and the last day of the month.
    pub fn days(self) -> (Day, Day) {
        let first = chrono::NaiveDate::from_ymd_opt(self.year, self.month, 1);
        let first = first.unwrap_or(chrono::NaiveDate::MIN);
        let next = first.checked_add_months(chrono::Months::new(1));
        let last = next.and_then(|next| next.pred_opt()).unwrap_or(first);
        (Day(first), Day(last))
    }

    /// The month a table name ends with, for a name that starts with `prefix`.
    pub fn from_table(prefix: &str, name: &str) -> Option<Month> {
        let digits = name.strip_prefix(prefix)?;
        let valid = digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_digit());
        let year = digits.get(..4)?.parse().ok().filter(|_| valid)?;
        let month = digits
            .get(4..)?
            .parse()
            .ok()
            .filter(|month| (1..=12).contains(month))?;
        Some(Month { year, month })
    }
}

/// The two tables of a month: lines by conversation, then the index by actor.
pub fn month_tables(month: Month) -> [String; 2] {
    let suffix = format!("{:04}{:02}", month.year, month.month);
    [
        format!("{CONVERSATION_PREFIX}{suffix}"),
        format!("{ACTOR_PREFIX}{suffix}"),
    ]
}

/// The key of a day: `20261220`.
pub fn day_key(day: Day) -> String {
    day.0.format("%Y%m%d").to_string()
}

/// The row key of the tombstone of a dropped day: it keeps the day's last generation, so a
/// day that comes back never reuses one.
pub fn tombstone_key(day: Day) -> String {
    format!("{}~", day_key(day))
}

/// The day a tombstone's row key names.
pub fn parse_tombstone(row: &str) -> Option<Day> {
    parse_day(row.strip_suffix('~')?)
}

/// The row key of the marker of one shard of a day.
pub fn marker_key(day: Day, shard: u32) -> String {
    format!("{}_{shard:010}", day_key(day))
}

/// The day key and shard of a marker's row key.
pub fn parse_marker(row: &str) -> Option<(&str, u32)> {
    let (day, shard) = row.split_once('_')?;
    (day.len() == 8).then_some(())?;
    Some((day, shard.parse().ok()?))
}

/// The day a day key names.
pub fn parse_day(key: &str) -> Option<Day> {
    let date = chrono::NaiveDate::parse_from_str(key, "%Y%m%d").ok()?;
    Some(Day(date))
}

/// The partition of the lines of one conversation on one day, in one generation.
pub fn conversation_key(day: Day, generation: u32, conversation: Option<Uuid>) -> String {
    format!(
        "{}.{generation:04}_{}",
        day_key(day),
        conversation_text(conversation)
    )
}

/// The partition keys of every conversation of one generation of one day: from, up to but
/// not including to.
pub fn generation_range(day: Day, generation: u32) -> (String, String) {
    let stem = format!("{}.{generation:04}", day_key(day));
    (format!("{stem}_"), format!("{stem}`"))
}

/// The conversation a partition key names.
pub fn parse_conversation(key: &str) -> Option<Option<Uuid>> {
    let (_, conversation) = key.split_once('_')?;
    match conversation {
        NONE => Some(None),
        text => Uuid::parse_str(text).ok().map(Some),
    }
}

fn conversation_text(conversation: Option<Uuid>) -> String {
    conversation.map_or_else(|| NONE.to_string(), |id| id.to_string())
}

/// The row key of a line: its shard, sequence number and record, in sort order.
pub fn row_key(shard: u32, seq: u64, record: Uuid) -> String {
    format!("{shard:010}_{seq:020}_{record}")
}

/// The row keys of one shard: from, up to but not including to.
pub fn shard_range(shard: u32) -> (String, String) {
    (format!("{shard:010}_"), format!("{shard:010}`"))
}

/// The shard and sequence number of a line's row key.
pub fn parse_row(row: &str) -> Option<(u32, u64)> {
    let mut parts = row.splitn(3, '_');
    let shard = parts.next()?.parse().ok()?;
    let seq = parts.next()?.parse().ok()?;
    Some((shard, seq))
}

/// The partition of the index entries of one actor on one day.
pub fn actor_key(actor: Uuid, day: Day) -> String {
    format!("{actor}_{}", day_key(day))
}

/// The partition keys of an actor's days from `from` to `to`: from, up to but not including to.
pub fn actor_range(actor: Uuid, from: Day, to: Day) -> (String, String) {
    (
        format!("{actor}_{}", day_key(from)),
        format!("{actor}_{}~", day_key(to)),
    )
}

/// The partition keys of every day of an actor before `before`: from, up to but not including to.
pub fn actor_before(actor: Uuid, before: Day) -> (String, String) {
    (format!("{actor}_"), format!("{actor}_{}", day_key(before)))
}

/// The day an actor's partition key names.
pub fn parse_actor_partition(key: &str) -> Option<Day> {
    parse_day(key.split_once('_')?.1)
}

/// How an actor is tied to a conversation on a day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    /// The actor wrote a line there.
    Author,
    /// A snapshot there listed the actor.
    Member,
}

impl Link {
    /// Whether a query for `role` wants entries of this link.
    pub fn wanted(self, role: ActorRole) -> bool {
        matches!(
            (self, role),
            (_, ActorRole::Both)
                | (Link::Author, ActorRole::Author)
                | (Link::Member, ActorRole::Member)
        )
    }

    fn letter(self) -> char {
        match self {
            Link::Author => 'a',
            Link::Member => 'm',
        }
    }
}

/// The row key of an index entry: one for each generation, link and conversation.
pub fn actor_row(generation: u32, link: Link, conversation: Option<Uuid>) -> String {
    format!(
        "{generation:04}_{}_{}",
        link.letter(),
        conversation_text(conversation)
    )
}

/// What an index entry's row key says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActorRow {
    pub generation: u32,
    pub link: Link,
    pub conversation: Option<Uuid>,
}

pub fn parse_actor_row(row: &str) -> Option<ActorRow> {
    let mut parts = row.splitn(3, '_');
    let generation = parts.next()?.parse().ok()?;
    let link = match parts.next()? {
        "a" => Link::Author,
        "m" => Link::Member,
        _ => return None,
    };
    let conversation = match parts.next()? {
        NONE => None,
        text => Some(Uuid::parse_str(text).ok()?),
    };
    Some(ActorRow {
        generation,
        link,
        conversation,
    })
}

/// The size of a text as Azure counts it: two bytes for each UTF-16 unit.
pub fn utf16_bytes(text: &str) -> usize {
    text.encode_utf16().count() * 2
}

/// Whether a table name is one Azure accepts: 3 to 63 letters and digits, a letter first.
pub fn valid_table_name(name: &str) -> bool {
    let starts = name
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic());
    starts && (3..=63).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> Day {
        text.parse().unwrap()
    }

    #[test]
    fn keys_sort_by_day_generation_shard_and_sequence() {
        let id = Uuid::from_u128(1);
        let early = conversation_key(day("2026-12-20"), 1, Some(id));
        let late = conversation_key(day("2026-12-21"), 0, Some(id));
        assert!(early < late);
        assert!(row_key(0, 9, id) < row_key(0, 10, id));
        assert!(row_key(0, 99, id) < row_key(1, 0, id));
    }

    #[test]
    fn ranges_exclude_the_next_generation_and_the_next_shard() {
        let id = Uuid::from_u128(1);
        let (from, to) = generation_range(day("2026-12-20"), 1);
        let inside = conversation_key(day("2026-12-20"), 1, Some(id));
        let next = conversation_key(day("2026-12-20"), 2, Some(id));
        let none = conversation_key(day("2026-12-20"), 1, None);
        assert!(inside >= from && inside < to && none >= from && none < to);
        assert!(next >= to);
        let (from, to) = shard_range(3);
        assert!(row_key(3, 0, id) >= from && row_key(3, u64::MAX, id) < to);
        assert!(row_key(4, 0, id) >= to);
    }

    #[test]
    fn the_actor_range_covers_its_days_and_no_other_actor() {
        let actor = Uuid::from_u128(7);
        let (from, to) = actor_range(actor, day("2026-12-20"), day("2026-12-22"));
        let last = actor_key(actor, day("2026-12-22"));
        let after = actor_key(actor, day("2026-12-23"));
        let other = actor_key(Uuid::from_u128(8), day("2026-12-21"));
        assert!(last >= from && last < to);
        assert!(after >= to);
        assert!(other < from || other >= to);
    }

    #[test]
    fn table_names_are_valid_and_name_their_month() {
        let month = Month::of(day("2026-02-03"));
        let [conversations, actors] = month_tables(month);
        assert_eq!(conversations, "pushauditc202602");
        assert!(valid_table_name(&conversations) && valid_table_name(&actors));
        assert!(valid_table_name(day_table()));
        assert_eq!(
            Month::from_table(CONVERSATION_PREFIX, &conversations),
            Some(month)
        );
        assert_eq!(Month::from_table(CONVERSATION_PREFIX, &actors), None);
        assert_eq!(Month::from_table(ACTOR_PREFIX, "pushaudita202613"), None);
        assert_eq!(Month::from_table(ACTOR_PREFIX, "pushaudita20261"), None);
        assert!(!valid_table_name("1abc") && !valid_table_name("ab"));
    }

    #[test]
    fn actor_rows_and_markers_round_trip() {
        let id = Uuid::from_u128(5);
        for (link, conversation) in [(Link::Author, Some(id)), (Link::Member, None)] {
            let parsed = parse_actor_row(&actor_row(12, link, conversation)).unwrap();
            assert_eq!(
                (parsed.generation, parsed.link, parsed.conversation),
                (12, link, conversation)
            );
        }
        assert_eq!(parse_actor_row("0001_x_none"), None);
        assert_eq!(parse_actor_row("0001_a_nope"), None);
        let marker = marker_key(day("2026-12-20"), 3);
        assert_eq!(parse_marker(&marker), Some(("20261220", 3)));
        assert_eq!(parse_marker("20261220"), None);
        assert_eq!(parse_day("20261220"), Some(day("2026-12-20")));
        assert_eq!(
            parse_tombstone(&tombstone_key(day("2026-12-20"))),
            Some(day("2026-12-20"))
        );
        assert_eq!(parse_tombstone("20261220"), None);
        let (first, last) = Month::of(day("2026-02-10")).days();
        assert_eq!((first, last), (day("2026-02-01"), day("2026-02-28")));
        assert_eq!(parse_row(&row_key(2, 9, id)), Some((2, 9)));
        let key = conversation_key(day("2026-12-20"), 0, Some(id));
        assert_eq!(parse_conversation(&key), Some(Some(id)));
        assert_eq!(parse_conversation("20261220.0000_none"), Some(None));
        let partition = actor_key(id, day("2026-12-20"));
        assert_eq!(parse_actor_partition(&partition), Some(day("2026-12-20")));
    }

    #[test]
    fn a_link_is_wanted_by_its_role_and_by_both() {
        assert!(Link::Author.wanted(ActorRole::Both) && Link::Member.wanted(ActorRole::Both));
        assert!(Link::Author.wanted(ActorRole::Author) && !Link::Author.wanted(ActorRole::Member));
        assert!(Link::Member.wanted(ActorRole::Member) && !Link::Member.wanted(ActorRole::Author));
    }

    #[test]
    fn utf16_bytes_counts_units_not_characters() {
        assert_eq!(utf16_bytes("ab"), 4);
        assert_eq!(utf16_bytes("é"), 2);
        assert_eq!(utf16_bytes("😀"), 4);
    }
}
