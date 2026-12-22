//! The table client against Azurite: tables, entities, versions, transactions and paging.

use push_audit_svc::hot::tables::store::{
    ANY, Entity, Filter, MAX_OPERATIONS, Operation, Outcome, TableError,
};

use crate::tables_world::TablesWorld;

fn insert(partition: &str, row: usize) -> Operation {
    Operation::Insert(Entity::new(partition, format!("{row:06}")).with("Text", "it's here"))
}

#[tokio::test]
async fn tables_are_made_listed_and_deleted_again_and_again() {
    let world = TablesWorld::new().await;
    let store = world.store();

    store.create_table("pushauditc202612").await.unwrap();
    store.create_table("pushauditc202612").await.unwrap();
    store.create_table("pushaudita202612").await.unwrap();
    let listed = store.list_tables("pushauditc").await.unwrap();
    store.delete_table("pushauditc202612").await.unwrap();
    store.delete_table("pushauditc202612").await.unwrap();

    assert_eq!(listed, ["pushauditc202612"]);
    let left = store.list_tables("pushaudit").await.unwrap();
    assert_eq!(left, ["pushaudita202612"]);
}

#[tokio::test]
async fn an_insert_twice_conflicts_and_a_stale_version_is_refused() {
    let world = TablesWorld::new().await;
    let store = world.store();
    store.create_table("pushauditdays").await.unwrap();
    let table = "pushauditdays";
    let first = [insert("p", 1)];

    let made = store.transact(table, "p", &first).await.unwrap();
    let again = store.transact(table, "p", &first).await.unwrap();

    assert!(matches!(made, Outcome::Done(ref versions) if versions[0].is_some()));
    assert_eq!(again, Outcome::Conflict);
    let held = store.get(table, "p", "000001").await.unwrap().unwrap();
    assert_eq!(held.text("Text"), Some("it's here"));
    let etag = held.etag.clone().unwrap();
    let change =
        |text: &str| Operation::merge(Entity::new("p", "000001").with("Text", text), &etag);
    let merged = store.transact(table, "p", &[change("one")]).await.unwrap();
    let stale = store.transact(table, "p", &[change("two")]).await.unwrap();
    let any = Operation::merge(Entity::new("p", "000001").with("Other", "x"), ANY);
    store.transact(table, "p", &[any]).await.unwrap();
    assert!(matches!(merged, Outcome::Done(_)));
    assert_eq!(stale, Outcome::PreconditionFailed);
    let kept = store.get(table, "p", "000001").await.unwrap().unwrap();
    assert_eq!(
        (kept.text("Text"), kept.text("Other")),
        (Some("one"), Some("x"))
    );
}

#[tokio::test]
async fn a_missing_table_or_entity_is_missing() {
    let world = TablesWorld::new().await;
    let store = world.store();
    store.create_table("pushauditdays").await.unwrap();

    let table = store
        .transact("pushaudita200001", "p", &[insert("p", 1)])
        .await
        .unwrap();
    let merge = Operation::merge(Entity::new("p", "9"), ANY);
    let entity = store
        .transact("pushauditdays", "p", &[merge])
        .await
        .unwrap();
    let deleted = store
        .transact("pushauditdays", "p", &[Operation::delete("9", ANY)])
        .await
        .unwrap();

    assert_eq!(
        (table, entity, deleted),
        (Outcome::Missing, Outcome::Missing, Outcome::Missing)
    );
    assert!(
        store
            .get("pushauditdays", "p", "9")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .query("pushaudita200001", &Filter::new())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_transaction_of_100_steps_is_done_and_one_of_101_never_leaves_the_client() {
    let world = TablesWorld::new().await;
    let store = world.store();
    store.create_table("pushauditdays").await.unwrap();
    let steps: Vec<Operation> = (0..=MAX_OPERATIONS).map(|row| insert("p", row)).collect();

    let done = store
        .transact("pushauditdays", "p", &steps[..MAX_OPERATIONS])
        .await
        .unwrap();
    let refused = store.transact("pushauditdays", "p", &steps).await;

    assert!(matches!(done, Outcome::Done(ref versions) if versions.len() == MAX_OPERATIONS));
    assert!(matches!(refused, Err(TableError::Refused(_))));
}

#[tokio::test]
async fn a_failed_step_undoes_the_transaction_and_a_delete_needs_the_right_version() {
    let world = TablesWorld::new().await;
    let store = world.store();
    let table = "pushauditdays";
    store.create_table(table).await.unwrap();
    store.transact(table, "p", &[insert("p", 1)]).await.unwrap();

    let both = store
        .transact(table, "p", &[insert("p", 2), insert("p", 1)])
        .await
        .unwrap();
    let stale = store
        .transact(table, "p", &[Operation::delete("000001", "W/\"nope\"")])
        .await
        .unwrap();
    let gone = store
        .transact(table, "p", &[Operation::delete("000001", ANY)])
        .await
        .unwrap();

    assert_eq!(both, Outcome::Conflict);
    assert_eq!(stale, Outcome::PreconditionFailed);
    assert!(matches!(gone, Outcome::Done(_)));
    assert!(store.query(table, &Filter::new()).await.unwrap().is_empty());
}

#[tokio::test]
async fn two_thousand_entities_page_back_in_key_order_and_a_filter_narrows_them() {
    let world = TablesWorld::new().await;
    let store = world.store();
    let table = "pushauditc202612";
    store.create_table(table).await.unwrap();
    for partition in ["a", "b"] {
        for start in (0..1000).step_by(MAX_OPERATIONS) {
            let steps: Vec<Operation> = (start..start + MAX_OPERATIONS)
                .map(|row| insert(partition, row))
                .collect();
            store.transact(table, partition, &steps).await.unwrap();
        }
    }

    let all = store.query(table, &Filter::new()).await.unwrap();
    let range = Filter::new()
        .partition_eq("b")
        .row_range("000010", "000020")
        .select(&["Text"]);
    let some = store.query(table, &range).await.unwrap();
    let tricky = Filter::new().property_eq("Text", "x' or PartitionKey ne 'a");
    let none = store.query(table, &tricky).await.unwrap();
    let quoted = Filter::new()
        .partition_eq("a")
        .property_eq("Text", "it's here");
    let found = store.query(table, &quoted).await.unwrap();

    assert_eq!(all.len(), 2000);
    let keys: Vec<(&str, &str)> = all
        .iter()
        .map(|e| (e.partition.as_str(), e.row.as_str()))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
    assert_eq!(some.len(), 10);
    assert_eq!(some[0].text("Text"), Some("it's here"));
    assert!(none.is_empty());
    assert_eq!(found.len(), 1000);
    assert!(all[0].etag.is_some());
}
