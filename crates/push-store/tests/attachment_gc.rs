//! Garbage collection of attachments runs on one replica at a time: a collector that finds
//! another one working skips at once, deleting nothing.
//!
//! Starts a Postgres container of its own (Docker must be running).

use std::time::Duration;

use chrono::{TimeDelta, Utc};
use push_domain::{Attachment, AttachmentId, AttachmentStore, GcReport, Quota, Store, Tx, UserId};
use push_store::PgStore;
use sqlx::postgres::PgPoolOptions;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;

#[tokio::test(flavor = "multi_thread")]
async fn a_second_collector_skips_while_one_is_working() {
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .expect("start a Postgres container (is Docker running?)");
    let port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("the Postgres port");
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .expect("connect");
    let store = PgStore::new(pool.clone());
    store.migrate().await.expect("migrate");

    let uploader = UserId::new();
    let mut tx = store.begin().await.unwrap();
    tx.insert_user(uploader).await.unwrap();
    tx.commit().await.unwrap();
    let created = Utc::now() - TimeDelta::hours(25);
    let expired = Attachment {
        id: AttachmentId::new(),
        uploader,
        conversation: None,
        message: None,
        ordinal: 0,
        media_type: "image/png".into(),
        size: 1,
        width: 1,
        height: 1,
        sha256: vec![0; 32],
        thumbnail: vec![1],
        created_at: created,
        claimed_at: None,
        file: push_domain::FileMeta::default(),
    };
    store.reserve_blob(expired.id).await.unwrap();
    store
        .put(
            expired.clone(),
            push_domain::attachments::BlobRecord::postgres(expired.id),
            &Quota::default(),
            1,
            created,
        )
        .await
        .unwrap();

    // Holding the upload's row makes the first collector wait inside its work.
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM messaging.attachments WHERE id = $1 FOR UPDATE")
        .bind(expired.id.0)
        .execute(&mut *holder)
        .await
        .unwrap();
    let first = tokio::spawn({
        let store = store.clone();
        async move { store.collect_garbage(Utc::now()).await }
    });
    let mut waited = 0;
    loop {
        let advisory: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if advisory > 0 {
            break;
        }
        waited += 1;
        assert!(waited < 500, "the first collector never took its lock");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let second =
        tokio::time::timeout(Duration::from_secs(10), store.collect_garbage(Utc::now())).await;
    holder.rollback().await.unwrap();
    let first = first.await.unwrap().unwrap();
    assert_eq!(
        second.expect("the second collector does not wait for the first"),
        Ok(GcReport::default())
    );
    assert_eq!(first.uploads, 1);
    assert_eq!(store.get(expired.id).await, Ok(None));
}
