//! A table service in memory, for the tests of the hot store. It answers as Azure does: an
//! insert of an entity that exists conflicts, a version that does not match is refused, and a
//! transaction changes everything or nothing.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;

use super::store::{
    ANY, Clause, Entity, Filter, Operation, Outcome, TableError, TableStore, validate,
};

type Table = BTreeMap<(String, String), Entity>;

#[derive(Default)]
struct State {
    tables: BTreeMap<String, Table>,
    version: u64,
}

#[derive(Default)]
pub struct MemoryTables {
    state: Mutex<State>,
}

impl MemoryTables {
    pub fn new() -> MemoryTables {
        MemoryTables::default()
    }
}

fn matches(filter: &Filter, entity: &Entity) -> bool {
    filter.clauses().iter().all(|clause| match clause {
        Clause::PartitionEq(key) => entity.partition == *key,
        Clause::PartitionRange(from, to) => entity.partition >= *from && entity.partition < *to,
        Clause::RowRange(from, to) => entity.row >= *from && entity.row < *to,
        Clause::PropertyEq(name, value) => entity.text(name) == Some(value.as_str()),
    })
}

fn projected(filter: &Filter, mut entity: Entity) -> Entity {
    if let Some(names) = filter.selected() {
        entity
            .properties
            .retain(|name, _| names.contains(&name.as_str()));
    }
    entity
}

impl State {
    fn next_version(&mut self) -> String {
        self.version += 1;
        format!("W/\"{}\"", self.version)
    }

    /// Does one step on `table`. `None` when it is done, else the reason it is not.
    fn apply(
        &mut self,
        table: &str,
        partition: &str,
        step: &Operation,
    ) -> Result<Option<String>, Outcome> {
        let version = self.next_version();
        let rows = self.tables.get_mut(table).ok_or(Outcome::Missing)?;
        match step {
            Operation::Insert(entity) => {
                let key = (entity.partition.clone(), entity.row.clone());
                if rows.contains_key(&key) {
                    return Err(Outcome::Conflict);
                }
                rows.insert(key, stored(entity.clone(), &version));
                Ok(Some(version))
            }
            Operation::InsertOrReplace(entity) => {
                let key = (entity.partition.clone(), entity.row.clone());
                rows.insert(key, stored(entity.clone(), &version));
                Ok(Some(version))
            }
            Operation::Merge { entity, if_match } => {
                let key = (entity.partition.clone(), entity.row.clone());
                let held = rows.get_mut(&key).ok_or(Outcome::Missing)?;
                check(held, if_match)?;
                held.properties.extend(entity.properties.clone());
                held.etag = Some(version.clone());
                Ok(Some(version))
            }
            Operation::Delete { row, if_match } => {
                let key = (partition.to_string(), row.clone());
                check(rows.get(&key).ok_or(Outcome::Missing)?, if_match)?;
                rows.remove(&key);
                Ok(None)
            }
        }
    }
}

fn stored(mut entity: Entity, version: &str) -> Entity {
    entity.etag = Some(version.to_string());
    entity
}

fn check(held: &Entity, if_match: &str) -> Result<(), Outcome> {
    match if_match == ANY || held.etag.as_deref() == Some(if_match) {
        true => Ok(()),
        false => Err(Outcome::PreconditionFailed),
    }
}

#[async_trait]
impl TableStore for MemoryTables {
    async fn create_table(&self, name: &str) -> Result<(), TableError> {
        self.state
            .lock()
            .unwrap()
            .tables
            .entry(name.into())
            .or_default();
        Ok(())
    }

    async fn delete_table(&self, name: &str) -> Result<(), TableError> {
        self.state.lock().unwrap().tables.remove(name);
        Ok(())
    }

    async fn list_tables(&self, prefix: &str) -> Result<Vec<String>, TableError> {
        let state = self.state.lock().unwrap();
        Ok(state
            .tables
            .keys()
            .filter(|name| name.starts_with(prefix))
            .cloned()
            .collect())
    }

    async fn query(&self, table: &str, filter: &Filter) -> Result<Vec<Entity>, TableError> {
        let state = self.state.lock().unwrap();
        let rows = state.tables.get(table).into_iter().flat_map(Table::values);
        Ok(rows
            .filter(|entity| matches(filter, entity))
            .map(|entity| projected(filter, entity.clone()))
            .collect())
    }

    async fn get(
        &self,
        table: &str,
        partition: &str,
        row: &str,
    ) -> Result<Option<Entity>, TableError> {
        let state = self.state.lock().unwrap();
        let key = (partition.to_string(), row.to_string());
        Ok(state
            .tables
            .get(table)
            .and_then(|rows| rows.get(&key))
            .cloned())
    }

    async fn transact(
        &self,
        table: &str,
        partition: &str,
        operations: &[Operation],
    ) -> Result<Outcome, TableError> {
        validate(partition, operations)?;
        let mut state = self.state.lock().unwrap();
        let before = state.tables.get(table).cloned();
        let mut versions = Vec::new();
        for step in operations {
            match state.apply(table, partition, step) {
                Ok(version) => versions.push(version),
                Err(outcome) => {
                    if let Some(rows) = before {
                        state.tables.insert(table.into(), rows);
                    }
                    return Ok(outcome);
                }
            }
        }
        Ok(Outcome::Done(versions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn with_row() -> (MemoryTables, String) {
        let tables = MemoryTables::new();
        tables.create_table("t").await.unwrap();
        let first = Entity::new("p", "1").with("A", "x");
        let outcome = tables
            .transact("t", "p", &[Operation::Insert(first)])
            .await
            .unwrap();
        let Outcome::Done(versions) = outcome else {
            panic!("{outcome:?}")
        };
        (tables, versions[0].clone().unwrap())
    }

    #[tokio::test]
    async fn an_insert_conflicts_and_a_merge_needs_the_version() {
        let (tables, version) = with_row().await;
        let again = Operation::Insert(Entity::new("p", "1"));
        let stale = Operation::merge(Entity::new("p", "1").with("A", "y"), "W/\"0\"");
        let right = Operation::merge(Entity::new("p", "1").with("B", "z"), &version);

        assert_eq!(
            tables.transact("t", "p", &[again]).await.unwrap(),
            Outcome::Conflict
        );
        assert_eq!(
            tables.transact("t", "p", &[stale]).await.unwrap(),
            Outcome::PreconditionFailed
        );
        let done = tables.transact("t", "p", &[right]).await.unwrap();
        assert!(matches!(done, Outcome::Done(_)));
        let held = tables.get("t", "p", "1").await.unwrap().unwrap();
        assert_eq!((held.text("A"), held.text("B")), (Some("x"), Some("z")));
        assert_ne!(held.etag.as_deref(), Some(version.as_str()));
    }

    #[tokio::test]
    async fn a_refused_step_undoes_the_whole_transaction() {
        let (tables, _) = with_row().await;
        let steps = [
            Operation::Insert(Entity::new("p", "2")),
            Operation::Insert(Entity::new("p", "1")),
        ];

        assert_eq!(
            tables.transact("t", "p", &steps).await.unwrap(),
            Outcome::Conflict
        );

        assert!(tables.get("t", "p", "2").await.unwrap().is_none());
        let missing = tables
            .transact("gone", "p", &[Operation::delete("1", ANY)])
            .await
            .unwrap();
        assert_eq!(missing, Outcome::Missing);
        let absent = tables
            .transact("t", "p", &[Operation::delete("9", ANY)])
            .await
            .unwrap();
        assert_eq!(absent, Outcome::Missing);
    }

    #[tokio::test]
    async fn queries_filter_project_and_list_in_key_order() {
        let (tables, _) = with_row().await;
        let rows = [Operation::Insert(
            Entity::new("p", "2").with("A", "y").with("B", "z"),
        )];
        tables.transact("t", "p", &rows).await.unwrap();

        let all = tables
            .query("t", &Filter::new().row_range("1", "3").select(&["A"]))
            .await
            .unwrap();
        let one = tables
            .query("t", &Filter::new().property_eq("A", "y"))
            .await
            .unwrap();

        assert_eq!(
            all.iter().map(|e| e.row.as_str()).collect::<Vec<_>>(),
            ["1", "2"]
        );
        assert!(all[1].text("B").is_none());
        assert_eq!(one.len(), 1);
        assert!(
            tables
                .query("gone", &Filter::new())
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(tables.list_tables("t").await.unwrap(), ["t"]);
        tables.delete_table("t").await.unwrap();
        assert!(tables.list_tables("").await.unwrap().is_empty());
    }
}
