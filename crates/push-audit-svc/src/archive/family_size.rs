//! How much of a day each event family takes, in uncompressed bytes and records. The sizes
//! tell an operator which family fills the quota. The kinds the trail writes itself have no
//! family and count as `trail`.

use std::collections::BTreeMap;

use push_audit::EventFamily;
use push_audit::record::RecordKind;
use serde::Deserialize;

/// The name that counts the records of kinds without a family.
pub const TRAIL: &str = "trail";

/// The bytes and records of one family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub bytes: u64,
    pub records: u64,
}

/// The sizes of the families in some lines of text, by family name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FamilySizes(BTreeMap<&'static str, Count>);

#[derive(Deserialize)]
struct Kinded {
    kind: String,
}

/// The family of a record kind named in a line: `trail` for the kinds without one and for
/// names that no kind has.
pub fn family_name(kind: &str) -> &'static str {
    RecordKind::from_name(kind)
        .and_then(RecordKind::family)
        .map_or(TRAIL, |family| family.as_str())
}

/// The name of a family as the ledger stores it: the family's own word, or `trail`.
pub fn stored_name(name: &str) -> &'static str {
    EventFamily::ALL
        .iter()
        .map(|family| family.as_str())
        .find(|word| *word == name)
        .unwrap_or(TRAIL)
}

impl FamilySizes {
    /// Adds every line of `text`, with its newline.
    pub fn add_text(&mut self, text: &str) {
        for line in text.split_inclusive('\n') {
            let kind = serde_json::from_str::<Kinded>(line.trim_end()).map(|kinded| kinded.kind);
            self.add(family_name(kind.as_deref().unwrap_or_default()), line.len());
        }
    }

    /// Adds one record of `bytes` to `family`.
    pub fn add(&mut self, family: &'static str, bytes: usize) {
        self.add_counted(family, bytes as u64, 1);
    }

    /// Adds
    /// Adds some records, with their bytes together, to a family.
    pub fn add_counted(&mut self, family: &'static str, bytes: u64, records: u64) {
        let count = self.0.entry(family).or_default();
        count.bytes += bytes;
        count.records += records;
    }

    pub fn iter(&self) -> impl Iterator<Item = (&'static str, Count)> + '_ {
        self.0.iter().map(|(family, count)| (*family, *count))
    }

    pub fn total_bytes(&self) -> u64 {
        self.0.values().map(|count| count.bytes).sum()
    }

    /// The sizes as parallel columns: names, bytes and records.
    pub fn columns(&self) -> (Vec<&'static str>, Vec<i64>, Vec<i64>) {
        let to_i64 = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        let mut columns = (Vec::new(), Vec::new(), Vec::new());
        for (family, count) in self.iter() {
            columns.0.push(family);
            columns.1.push(to_i64(count.bytes));
            columns.2.push(to_i64(count.records));
        }
        columns
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENT: &str = "{\"actor\":{\"kind\":\"person\"},\"kind\":\"message.sent\"}\n";
    const ACTION: &str = "{\"kind\":\"agent.action\"}\n";
    const CONFIG: &str = "{\"kind\":\"audit.config\"}\n";

    #[test]
    fn two_families_and_the_trail_sum_to_the_text_of_the_day() {
        let text = [SENT, ACTION, SENT, CONFIG].concat();
        let mut sizes = FamilySizes::default();

        sizes.add_text(&text);

        let counts: Vec<_> = sizes.iter().collect();
        assert_eq!(
            counts,
            [
                (
                    "agentActions",
                    Count {
                        bytes: ACTION.len() as u64,
                        records: 1
                    }
                ),
                (
                    "messages",
                    Count {
                        bytes: 2 * SENT.len() as u64,
                        records: 2
                    }
                ),
                (
                    TRAIL,
                    Count {
                        bytes: CONFIG.len() as u64,
                        records: 1
                    }
                ),
            ]
        );
        assert_eq!(sizes.total_bytes(), text.len() as u64);
    }

    #[test]
    fn a_stored_family_name_keeps_its_word_and_an_unknown_one_is_trail() {
        assert_eq!(stored_name("agentActions"), "agentActions");
        assert_eq!(stored_name("trail"), TRAIL);
        assert_eq!(stored_name("whatever"), TRAIL);
    }

    #[test]
    fn a_line_without_a_known_kind_counts_as_trail() {
        let mut sizes = FamilySizes::default();

        sizes.add_text("not json\n{\"kind\":\"nothing.like.it\"}\n");

        assert_eq!(sizes.iter().collect::<Vec<_>>().len(), 1);
        assert_eq!(family_name("nothing.like.it"), TRAIL);
    }
}
