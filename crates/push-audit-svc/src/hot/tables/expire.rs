//! Deleting the lines of a person whose retention is over. The index by actor names the
//! conversations the person wrote in, on each day, in every generation. The member entries
//! stay, as the member lists of other records do in PostgreSQL.

use push_audit::record::Day;
use uuid::Uuid;

use super::TableHot;
use super::layout::{
    ACTOR_PREFIX, Link, Month, actor_before, conversation_key, month_tables, parse_actor_partition,
    parse_actor_row,
};
use super::store::{ANY, Filter, MAX_OPERATIONS, Operation, Outcome};
use crate::hot::HotError;

/// What an index entry says about a line the person wrote.
struct Authored {
    day: Day,
    generation: u32,
    conversation: Option<Uuid>,
    partition: String,
    row: String,
}

impl TableHot {
    /// The entries of the lines `subject` wrote before `before`, in every generation.
    async fn authored(&self, subject: Uuid, before: Day) -> Result<Vec<Authored>, HotError> {
        let (from, to) = actor_before(subject, before);
        let filter = Filter::new().partition_range(&from, &to);
        let mut found = Vec::new();
        for name in self.store.list_tables(ACTOR_PREFIX).await? {
            let entries = self.store.query(&name, &filter).await?;
            for entity in entries {
                let day = parse_actor_partition(&entity.partition);
                let entry = parse_actor_row(&entity.row).filter(|entry| entry.link == Link::Author);
                if let (Some(day), Some(entry)) = (day, entry) {
                    found.push(Authored {
                        day,
                        generation: entry.generation,
                        conversation: entry.conversation,
                        partition: entity.partition,
                        row: entity.row,
                    });
                }
            }
        }
        Ok(found)
    }

    /// Deletes the rows of one partition, and returns how many were there.
    async fn delete_rows(
        &self,
        table: &str,
        partition: &str,
        rows: &[String],
    ) -> Result<usize, HotError> {
        let mut deleted = 0;
        for chunk in rows.chunks(MAX_OPERATIONS) {
            let steps: Vec<Operation> = chunk
                .iter()
                .map(|row| Operation::delete(row, ANY))
                .collect();
            if let Outcome::Done(_) = self.store.transact(table, partition, &steps).await? {
                deleted += chunk.len();
                continue;
            }
            for step in steps {
                let outcome = self.store.transact(table, partition, &[step]).await?;
                deleted += usize::from(matches!(outcome, Outcome::Done(_)));
            }
        }
        Ok(deleted)
    }

    /// Deletes the lines `subject` wrote before `before`, and returns how many of the current
    /// generations were deleted.
    pub(super) async fn expire(&self, subject: Uuid, before: Day) -> Result<u64, HotError> {
        let days = self.all_day_rows().await?;
        let mut removed = 0;
        for entry in self.authored(subject, before).await? {
            let [conversations, actors] = month_tables(Month::of(entry.day));
            let partition = conversation_key(entry.day, entry.generation, entry.conversation);
            let filter = Filter::new()
                .partition_eq(&partition)
                .property_eq("Actor", &subject.to_string())
                .select(&["Actor"]);
            let rows: Vec<String> = self
                .store
                .query(&conversations, &filter)
                .await?
                .into_iter()
                .map(|line| line.row)
                .collect();
            let deleted = self.delete_rows(&conversations, &partition, &rows).await?;
            let current = days
                .get(&entry.day)
                .is_some_and(|row| row.generation == entry.generation);
            removed += if current { deleted as u64 } else { 0 };
            self.delete_rows(&actors, &entry.partition, &[entry.row])
                .await?;
        }
        Ok(removed)
    }
}
