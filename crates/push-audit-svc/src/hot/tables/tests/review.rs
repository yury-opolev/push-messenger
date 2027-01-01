//! Review fixes: generations that never come back, month tables that are in use, and
//! transactions that must finish.

use std::sync::Mutex;

use async_trait::async_trait;

use super::*;
use crate::hot::tables::layout::{Month, day_table, month_tables};
use crate::hot::tables::store::{Entity, Filter, Operation, Outcome, TableError, TableStore};
use crate::hot::{HotError, HotMaintenance, HotReader, HotWriter, Query};

fn hot_over(store: Arc<dyn TableStore>) -> TableHot {
    TableHot {
        store,
        stores: stores(),
        held: Default::default(),
        renew_every: super::super::lease::RENEW_EVERY,
    }
}

/// A store that answers some transactions with a failure instead of doing them.
struct Failing {
    inner: Arc<MemoryTables>,
    /// How many transactions on month tables still fail with `TableBeingDeleted`.
    deleting: Mutex<u32>,
    /// Whether a transaction with a delete answers that its entity is missing.
    refuse_deletes: bool,
}

impl Failing {
    fn deleting(&self) -> Result<(), TableError> {
        let mut left = self.deleting.lock().unwrap();
        match *left {
            0 => Ok(()),
            _ => {
                *left -= 1;
                Err(TableError::Status {
                    status: 409,
                    code: "TableBeingDeleted".into(),
                })
            }
        }
    }
}

#[async_trait]
impl TableStore for Failing {
    async fn create_table(&self, name: &str) -> Result<(), TableError> {
        self.inner.create_table(name).await
    }

    async fn delete_table(&self, name: &str) -> Result<(), TableError> {
        self.inner.delete_table(name).await
    }

    async fn list_tables(&self, prefix: &str) -> Result<Vec<String>, TableError> {
        self.inner.list_tables(prefix).await
    }

    async fn query(&self, table: &str, filter: &Filter) -> Result<Vec<Entity>, TableError> {
        self.inner.query(table, filter).await
    }

    async fn get(
        &self,
        table: &str,
        partition: &str,
        row: &str,
    ) -> Result<Option<Entity>, TableError> {
        self.inner.get(table, partition, row).await
    }

    async fn transact(
        &self,
        table: &str,
        partition: &str,
        steps: &[Operation],
    ) -> Result<Outcome, TableError> {
        let deletes = steps
            .iter()
            .any(|step| matches!(step, Operation::Delete { .. }));
        if self.refuse_deletes && deletes {
            return Ok(Outcome::Missing);
        }
        if table != day_table() {
            self.deleting()?;
        }
        self.inner.transact(table, partition, steps).await
    }
}

fn failing(deleting: u32, refuse_deletes: bool) -> (Arc<MemoryTables>, TableHot) {
    let inner = Arc::new(MemoryTables::new());
    let store = Failing {
        inner: inner.clone(),
        deleting: Mutex::new(deleting),
        refuse_deletes,
    };
    (inner, hot_over(Arc::new(store)))
}

fn lines_of(target: &str, actor: u128) -> Vec<HotLine> {
    vec![Chain::new(target).push(actor, Some(101), None)]
}

#[tokio::test]
async fn a_day_that_comes_back_after_a_drop_never_shows_the_lines_it_had_before() {
    let (tables, hot) = rig();
    let today = day_of_this_month();
    let target = day(&today);
    let (old, new) = (lines_of(&today, 1), lines_of(&today, 2));
    let first = load(&hot, &today, &old).await;
    hot.drop_day(target).await.unwrap();
    drop(first);

    let _second = load(&hot, &today, &new).await;

    let seen = hot.day_lines(target, 0).await.unwrap();
    assert_eq!(seen, [new[0].text.clone()]);
    let query = Query {
        from: target,
        to: target,
        conversation: None,
        actor: None,
    };
    let candidates = hot.candidates(&query).await.unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(hot.days().await.unwrap()[0].bytes, new[0].text.len() as u64);
    let [conversations, _] = month_tables(Month::of(target));
    let stored = tables.query(&conversations, &Filter::new()).await.unwrap();
    assert_eq!(
        stored.len(),
        2,
        "the old line is still stored, and unreachable"
    );
}

#[tokio::test]
async fn a_month_table_stays_while_a_day_of_the_month_is_loading() {
    let (tables, hot) = rig();
    let _loaded = load(&hot, "2025-01-10", &lines_of("2025-01-10", 1)).await;
    let loading = day("2025-01-11");
    hot.ensure_days(loading, loading).await.unwrap();
    hot.insert(&lines_of("2025-01-11", 1)).await.unwrap();

    hot.drop_day(day("2025-01-10")).await.unwrap();

    let [conversations, _] = month_tables(Month::of(loading));
    assert!(
        tables
            .list_tables("pushaudit")
            .await
            .unwrap()
            .contains(&conversations)
    );
    assert_eq!(hot.day_lines(loading, 0).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_month_table_that_went_during_a_load_fails_the_marker() {
    let (tables, hot) = rig();
    let target = day("2025-01-10");
    hot.ensure_days(target, target).await.unwrap();
    let _lock = hot.try_lock_day(target).await.unwrap().unwrap();
    hot.reset_day(target).await.unwrap();
    hot.insert(&lines_of("2025-01-10", 1)).await.unwrap();
    for table in month_tables(Month::of(target)) {
        tables.delete_table(&table).await.unwrap();
    }

    let marked = hot.mark_loaded(&loaded(target, 1)).await;

    assert!(matches!(marked, Err(HotError::Refused(_))), "{marked:?}");
    assert!(hot.loaded_days(target, target).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_table_that_is_being_deleted_is_waited_for() {
    let (tables, hot) = failing(3, false);
    let target = day("2026-12-20");
    hot.ensure_days(target, target).await.unwrap();

    hot.insert(&lines_of("2026-12-20", 1)).await.unwrap();

    assert_eq!(tables.list_tables("pushauditc").await.unwrap().len(), 1);
    assert_eq!(
        hot.candidates(&Query {
            from: target,
            to: target,
            conversation: None,
            actor: None
        })
        .await
        .unwrap()
        .len(),
        1
    );
}

#[tokio::test]
async fn a_table_that_stays_in_deletion_is_an_error() {
    let (_, hot) = failing(1000, false);
    let target = day("2026-12-20");
    hot.ensure_days(target, target).await.unwrap();

    let inserted = hot.insert(&lines_of("2026-12-20", 1)).await;

    assert!(
        matches!(
            inserted,
            Err(HotError::Tables(TableError::Status { status: 409, .. }))
        ),
        "{inserted:?}"
    );
}

#[tokio::test]
async fn a_drop_that_did_not_happen_is_an_error() {
    let (_, hot) = failing(0, true);
    let target = day("2026-12-20");
    let _lock = load(&hot, "2026-12-20", &lines_of("2026-12-20", 1)).await;

    let dropped = hot.drop_day(target).await;

    assert!(matches!(dropped, Err(HotError::Refused(_))), "{dropped:?}");
    assert_eq!(hot.days().await.unwrap().len(), 1);
}
