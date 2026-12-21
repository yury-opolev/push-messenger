//! Reading lines: the candidates of a query, the lines of a day and the days that were loaded.
//! A query reads a superset and the matcher decides, as it does for PostgreSQL.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::{StreamExt, TryStreamExt, stream};
use push_audit::record::Day;
use uuid::Uuid;

use super::TableHot;
use super::layout::{
    Month, actor_range, conversation_key, generation_range, month_tables, parse_actor_partition,
    parse_actor_row, parse_row, shard_range,
};
use super::resolve::Resolver;
use super::state::DayRow;
use super::store::{Entity, Filter};
use crate::hot::query::ActorRole;
use crate::hot::{HotError, HotLine, Query};

/// How many queries run at once.
const CONCURRENCY: usize = 8;

/// The conversations a query reads: `None` for all of them.
type Conversations = Option<BTreeSet<Option<Uuid>>>;

/// One read: a table of conversations and what to read in it.
type Job = (String, Filter);

/// The reads that give each day's lines of `conversations`.
fn jobs(days: &BTreeMap<Day, DayRow>, conversations: &Conversations) -> Vec<Job> {
    let mut jobs = Vec::new();
    for row in days.values() {
        let [table, _] = month_tables(Month::of(row.day));
        match conversations {
            None => {
                let (from, to) = generation_range(row.day, row.generation);
                jobs.push((table, Filter::new().partition_range(&from, &to)));
            }
            Some(set) => {
                for conversation in set {
                    let key = conversation_key(row.day, row.generation, *conversation);
                    jobs.push((table.clone(), Filter::new().partition_eq(&key)));
                }
            }
        }
    }
    jobs
}

/// The conversation an index entry ties the actor to, when the entry is of the day's current
/// generation and of a link that `role` wants.
fn tied(entry: &Entity, role: ActorRole, days: &BTreeMap<Day, DayRow>) -> Option<Option<Uuid>> {
    let day = parse_actor_partition(&entry.partition)?;
    let row = parse_actor_row(&entry.row)?;
    let current = days.get(&day)?.generation == row.generation;
    (current && row.link.wanted(role)).then_some(row.conversation)
}

impl TableHot {
    /// The conversations whose lines may match: the one asked for, those the actor is tied to
    /// by `role`, or `None` when the query holds all.
    async fn wanted_conversations(
        &self,
        query: &Query,
        days: &BTreeMap<Day, DayRow>,
    ) -> Result<Conversations, HotError> {
        if let Some(conversation) = query.conversation {
            return Ok(Some(BTreeSet::from([Some(conversation)])));
        }
        let Some((actor, role)) = query.actor else {
            return Ok(None);
        };
        let (from, to) = actor_range(actor, query.from, query.to);
        let filter = Filter::new().partition_range(&from, &to);
        let months: BTreeSet<Month> = days.keys().map(|day| Month::of(*day)).collect();
        let mut found = BTreeSet::new();
        for month in months {
            let [_, table] = month_tables(month);
            let entries = self.store.query(&table, &filter).await?;
            found.extend(entries.iter().filter_map(|entry| tied(entry, role, days)));
        }
        Ok(Some(found))
    }
    async fn read_jobs(&self, jobs: Vec<Job>) -> Result<Vec<Entity>, HotError> {
        let reads = stream::iter(jobs)
            .map(|(table, filter)| async move { self.store.query(&table, &filter).await });
        let pages: Vec<Vec<Entity>> = reads.buffer_unordered(CONCURRENCY).try_collect().await?;
        Ok(pages.into_iter().flatten().collect())
    }

    pub(super) async fn find_candidates(&self, query: &Query) -> Result<Vec<HotLine>, HotError> {
        let days = self.day_rows(query.from, query.to).await?;
        let conversations = self.wanted_conversations(query, &days).await?;
        let entities = self.read_jobs(jobs(&days, &conversations)).await?;
        let mut resolver = Resolver::new(&self.stores);
        let mut lines = Vec::with_capacity(entities.len());
        for entity in &entities {
            lines.push(HotLine::parse(&resolver.text(entity).await?)?);
        }
        lines.sort_by_key(|line| (line.day, line.shard, line.seq, line.record_id));
        lines.dedup_by_key(|line| (line.day, line.record_id));
        Ok(lines)
    }

    pub(super) async fn lines_of_day(&self, day: Day, shard: u32) -> Result<Vec<String>, HotError> {
        let Some(row) = self.day_row(day).await? else {
            return Ok(Vec::new());
        };
        let (from, to) = generation_range(day, row.generation);
        let (first, last) = shard_range(shard);
        let filter = Filter::new()
            .partition_range(&from, &to)
            .row_range(&first, &last);
        let [table, _] = month_tables(Month::of(day));
        let mut entities = self.store.query(&table, &filter).await?;
        entities.sort_by_key(|entity| parse_row(&entity.row).map(|(_, seq)| seq));
        let mut resolver = Resolver::new(&self.stores);
        let mut lines = Vec::with_capacity(entities.len());
        for entity in &entities {
            lines.push(resolver.text(entity).await?);
        }
        Ok(lines)
    }
}
