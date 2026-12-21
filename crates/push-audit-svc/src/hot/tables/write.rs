//! Writing lines: one entity for each line by conversation, and index entries by actor. A
//! line that is too big for an entity is stored as a reference to its place in the archive.

use std::collections::BTreeMap;

use futures_util::{StreamExt, TryStreamExt, stream};
use push_audit::record::Day;
use sha2::{Digest, Sha256};

use super::TableHot;
use super::layout::{
    Link, Month, actor_key, actor_row, conversation_key, month_tables, row_key, utf16_bytes,
};
use super::store::{Entity, MAX_OPERATIONS, Operation, Outcome, TableError};
use crate::hot::{HotError, HotLine};

/// The most bytes of one text property: 64 KiB, which Azure counts as UTF-16.
const MAX_TEXT_BYTES: usize = 64 * 1024;

/// The most bytes of one transaction that this store sends. The service takes 4 MiB.
const MAX_TRANSACTION_BYTES: usize = 3_500_000;

/// The waits before each new attempt at a table that is being deleted. Azure takes about 40
/// seconds to finish a deletion, so the keeper tries again on its next pass.
const DELETING_WAITS: [std::time::Duration; 5] = [
    std::time::Duration::from_millis(50),
    std::time::Duration::from_millis(100),
    std::time::Duration::from_millis(200),
    std::time::Duration::from_millis(400),
    std::time::Duration::from_millis(800),
];

/// How many requests of the index run at once.
const CONCURRENCY: usize = 16;

/// The entities of a day's lines.
#[derive(Default)]
pub(super) struct Prepared {
    pub(super) conversations: Vec<Entity>,
    pub(super) actors: Vec<Entity>,
}

fn is_deleting(error: &TableError) -> bool {
    matches!(error, TableError::Status { status: 409, code } if code == "TableBeingDeleted")
}

/// The hex of the SHA-256 of a text.
pub(super) fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// The entity of a line by conversation. `None` for a line too big to keep.
fn conversation_entity(line: &HotLine, generation: u32) -> Option<Entity> {
    let partition = conversation_key(line.day, generation, line.conversation_id);
    let row = row_key(line.shard, line.seq, line.record_id);
    let entity = Entity::new(partition, row)
        .with("Actor", line.actor_id.to_string())
        .with("Kind", line.kind.as_str())
        .with("Size", line.text.len().to_string());
    if utf16_bytes(&line.text) <= MAX_TEXT_BYTES {
        return Some(entity.with("Line", line.text.as_str()));
    }
    let origin = line.origin.as_ref()?;
    let place = format!("{}\n{}", origin.object, origin.index);
    Some(entity.with("Ref", place).with("Sha", digest(&line.text)))
}

fn index_entity(actor: uuid::Uuid, day: Day, row: String) -> Entity {
    Entity::new(actor_key(actor, day), row)
}

/// The entities of the lines of one day, in `generation`.
pub(super) fn prepare(lines: &[&HotLine], generation: u32) -> Prepared {
    let mut prepared = Prepared::default();
    let mut actors = BTreeMap::new();
    for line in lines {
        let Some(entity) = conversation_entity(line, generation) else {
            tracing::warn!(
                day = %line.day,
                record = %line.record_id,
                "a line is too big for the hot store and has no place in the archive yet; it stays in the archive"
            );
            continue;
        };
        prepared.conversations.push(entity);
        let conversation = line.conversation_id;
        let author = actor_row(generation, Link::Author, conversation);
        actors.insert(
            (line.actor_id, author.clone()),
            index_entity(line.actor_id, line.day, author),
        );
        let members = line
            .members
            .iter()
            .flatten()
            .filter(|_| conversation.is_some());
        for member in members {
            let row = actor_row(generation, Link::Member, conversation);
            actors.insert((*member, row.clone()), index_entity(*member, line.day, row));
        }
    }
    prepared.actors = actors.into_values().collect();
    prepared
}

/// Groups entities by partition, each group in order.
fn by_partition(entities: Vec<Entity>) -> BTreeMap<String, Vec<Entity>> {
    let mut groups: BTreeMap<String, Vec<Entity>> = BTreeMap::new();
    for entity in entities {
        groups
            .entry(entity.partition.clone())
            .or_default()
            .push(entity);
    }
    groups
}

/// Splits entities into groups that fit one transaction.
fn chunked(entities: Vec<Entity>) -> Vec<Vec<Entity>> {
    let mut chunks: Vec<Vec<Entity>> = Vec::new();
    let mut bytes = 0;
    for entity in entities {
        let size = entity.size();
        let full = chunks.last().is_none_or(|last| {
            last.len() >= MAX_OPERATIONS || bytes + size > MAX_TRANSACTION_BYTES
        });
        if full {
            chunks.push(Vec::new());
            bytes = 0;
        }
        bytes += size;
        chunks
            .last_mut()
            .expect("a chunk was just pushed")
            .push(entity);
    }
    chunks
}

impl TableHot {
    /// Runs a transaction, and runs it again after it made the table when it was not there.
    /// A table that is being deleted is waited for a few times, then reported.
    pub(super) async fn transact_making(
        &self,
        table: &str,
        partition: &str,
        steps: &[Operation],
    ) -> Result<Outcome, HotError> {
        let mut waits = DELETING_WAITS.iter();
        loop {
            match self.transact_once(table, partition, steps).await {
                Err(HotError::Tables(error)) if is_deleting(&error) => match waits.next() {
                    Some(wait) => tokio::time::sleep(*wait).await,
                    None => return Err(error.into()),
                },
                done => return done,
            }
        }
    }

    async fn transact_once(
        &self,
        table: &str,
        partition: &str,
        steps: &[Operation],
    ) -> Result<Outcome, HotError> {
        let outcome = self.store.transact(table, partition, steps).await?;
        if outcome != Outcome::Missing {
            return Ok(outcome);
        }
        self.store.create_table(table).await?;
        Ok(self.store.transact(table, partition, steps).await?)
    }
    /// Inserts entities of one partition. One that exists is left as it is.
    pub(super) async fn insert_all(
        &self,
        table: &str,
        partition: &str,
        entities: Vec<Entity>,
    ) -> Result<(), HotError> {
        for chunk in chunked(entities) {
            let steps: Vec<Operation> = chunk.iter().cloned().map(Operation::Insert).collect();
            match self.transact_making(table, partition, &steps).await? {
                Outcome::Done(_) => {}
                Outcome::Conflict => self.insert_apart(table, partition, steps).await?,
                _ => {
                    return Err(TableError::Malformed(
                        "a table is not there after it was made".into(),
                    )
                    .into());
                }
            }
        }
        Ok(())
    }

    /// Inserts the steps one at a time, for a batch that met an entity that exists.
    async fn insert_apart(
        &self,
        table: &str,
        partition: &str,
        steps: Vec<Operation>,
    ) -> Result<(), HotError> {
        for step in steps {
            let outcome = self.transact_making(table, partition, &[step]).await?;
            if !matches!(outcome, Outcome::Done(_) | Outcome::Conflict) {
                return Err(TableError::Malformed("an insert found no table".into()).into());
            }
        }
        Ok(())
    }

    async fn upsert_all(
        &self,
        table: &str,
        partition: String,
        entities: Vec<Entity>,
    ) -> Result<(), HotError> {
        for chunk in chunked(entities) {
            let steps: Vec<Operation> = chunk.into_iter().map(Operation::InsertOrReplace).collect();
            if !matches!(
                self.transact_making(table, &partition, &steps).await?,
                Outcome::Done(_)
            ) {
                return Err(TableError::Malformed("an upsert did not finish".into()).into());
            }
        }
        Ok(())
    }

    /// Writes the lines by conversation, then the index, so an entry never points at nothing.
    async fn write(&self, day: Day, prepared: Prepared) -> Result<(), HotError> {
        let [conversations, actors] = month_tables(Month::of(day));
        for (partition, entities) in by_partition(prepared.conversations) {
            self.insert_all(&conversations, &partition, entities)
                .await?;
        }
        let jobs = by_partition(prepared.actors).into_iter();
        let table = actors.as_str();
        stream::iter(jobs)
            .map(|(partition, entities)| self.upsert_all(table, partition, entities))
            .buffer_unordered(CONCURRENCY)
            .try_collect::<Vec<_>>()
            .await?;
        Ok(())
    }

    pub(super) async fn insert_lines(&self, lines: &[HotLine]) -> Result<(), HotError> {
        let mut days: BTreeMap<Day, Vec<&HotLine>> = BTreeMap::new();
        for line in lines {
            days.entry(line.day).or_default().push(line);
        }
        for (day, lines) in days {
            let row = self.ensure_day(day).await?;
            self.write(day, prepare(&lines, row.generation)).await?;
        }
        Ok(())
    }
}
