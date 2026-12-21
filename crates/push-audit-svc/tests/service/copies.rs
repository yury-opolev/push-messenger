//! The queue of attachment copies, the sizes of the event families and the access of message-svc
//! to the copy table, against PostgreSQL.

use std::sync::Arc;

use push_audit::AuditConfig;
use push_audit::record::Day;
use push_audit_svc::Trail;
use push_audit_svc::archive::family_size::FamilySizes;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::attachments::{CopyQueue, PgCopyQueue};
use push_audit_svc::lock_probe::Backend;
use push_audit_svc::sink::TrailStore;
use push_audit_svc::status::StatusSources;
use push_audit_svc::status::sources::PgStatusSources;
use push_store::Connector;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use crate::common::day;
use crate::hot_store::day_lines;
use crate::hot_world::HotWorld;
use crate::world::World;

const INSERT: &str = "INSERT INTO messaging.audit_attachment_copy \
    (object_id, attachment_id, subject, day, envelope, sha256, queued_at, next_attempt) \
    VALUES ($1, $1, $2, '2026-12-20', '{}', $3, now(), now())";

async fn queued(world: &World, object: u128) -> Uuid {
    let id = Uuid::from_u128(object);
    sqlx::query(INSERT)
        .bind(id)
        .bind(Uuid::from_u128(5))
        .bind(vec![7u8; 32])
        .execute(&world.owner)
        .await
        .unwrap();
    id
}

async fn rows(world: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM messaging.audit_attachment_copy")
        .fetch_one(&world.owner)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_due_row_is_read_whole_and_removed_when_its_copy_is_done() {
    let world = World::new().await;
    let id = queued(&world, 1).await;
    let mut connection = PgConnection::connect_with(&world.drain_options())
        .await
        .unwrap();
    let trail = Trail::of(&AuditConfig::default());
    let mut queue = PgCopyQueue {
        connection: &mut connection,
        trail: &trail,
    };

    let due = queue.due(10).await.unwrap();
    queue.done(&due[0]).await.unwrap();

    assert_eq!(due.len(), 1);
    assert_eq!(due[0].object_id, id);
    assert_eq!(due[0].subject, Uuid::from_u128(5));
    assert_eq!(due[0].object_name(), format!("attachments/2026-12-20/{id}"));
    assert_eq!(rows(&world).await, 0);
}

#[tokio::test]
async fn a_failed_copy_removes_its_row_and_queues_its_record_in_one_step() {
    let world = World::new().await;
    queued(&world, 2).await;
    let mut connection = PgConnection::connect_with(&world.drain_options())
        .await
        .unwrap();
    let trail = Trail::of(&AuditConfig::default());
    let mut queue = PgCopyQueue {
        connection: &mut connection,
        trail: &trail,
    };
    let due = queue.due(10).await.unwrap();

    queue.failed(&due[0], "source_missing").await.unwrap();

    assert_eq!(rows(&world).await, 0);
    let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM messaging.audit_outbox")
        .fetch_all(&world.owner)
        .await
        .unwrap();
    assert_eq!(kinds, ["attachment.copy_failed"]);
}

#[tokio::test]
async fn a_retried_row_waits_longer_each_time() {
    let world = World::new().await;
    let id = queued(&world, 3).await;
    let mut connection = PgConnection::connect_with(&world.drain_options())
        .await
        .unwrap();
    let trail = Trail::of(&AuditConfig::default());
    let mut queue = PgCopyQueue {
        connection: &mut connection,
        trail: &trail,
    };
    let due = queue.due(10).await.unwrap();

    queue.retry(&due[0]).await.unwrap();

    assert!(queue.due(10).await.unwrap().is_empty());
    let attempts: i32 = sqlx::query_scalar(
        "SELECT attempts FROM messaging.audit_attachment_copy WHERE object_id = $1",
    )
    .bind(id)
    .fetch_one(&world.owner)
    .await
    .unwrap();
    assert_eq!(attempts, 1);
}

#[tokio::test]
async fn message_svc_queues_a_copy_and_reads_only_the_object_ids() {
    let world = World::new().await;
    let mut runtime = PgConnection::connect(&world.runtime_url).await.unwrap();

    let inserted = sqlx::query(INSERT)
        .bind(Uuid::from_u128(4))
        .bind(Uuid::from_u128(5))
        .bind(vec![7u8; 32])
        .execute(&mut runtime)
        .await;
    let ids = sqlx::query("SELECT object_id FROM messaging.audit_attachment_copy")
        .fetch_all(&mut runtime)
        .await;
    let secrets = sqlx::query("SELECT envelope FROM messaging.audit_attachment_copy")
        .fetch_all(&mut runtime)
        .await;
    let removed = sqlx::query("DELETE FROM messaging.audit_attachment_copy")
        .execute(&mut runtime)
        .await;

    assert!(inserted.is_ok());
    assert_eq!(ids.unwrap().len(), 1);
    assert!(secrets.is_err(), "the runtime role must not read envelopes");
    assert!(removed.is_err(), "the runtime role must not remove rows");
}

#[tokio::test]
async fn the_sizes_of_a_day_are_recorded_again_without_adding_up_and_split_the_archive() {
    let world = World::new().await;
    let mut drain = world.drain().await;
    let mut sizes = FamilySizes::default();
    sizes.add_counted("messages", 300, 3);
    sizes.add_counted("edits", 100, 1);
    let target = day("2026-12-20");

    drain.record_sizes(0, target, &sizes).await.unwrap();
    drain.record_sizes(0, target, &sizes).await.unwrap();

    let connector = Connector::from_options(world.drain_options());
    let archive = TrailStore::new(Arc::new(object_store::memory::InMemory::new()));
    let sources = PgStatusSources::live(&connector, &archive, None, Backend::Azure);
    let families = sources.families().await.unwrap();
    let recorded: Vec<_> = families
        .archive
        .iter()
        .map(|(name, c)| (name, c.bytes))
        .collect();
    assert_eq!(recorded, [("edits", 100), ("messages", 300)]);
}

#[tokio::test]
async fn the_hot_rows_are_counted_by_family_through_the_maintenance_role() {
    let hot_world = HotWorld::new().await;
    let hot = hot_world.hot().await;
    let first: Day = day("2026-12-20");
    hot.maintenance().ensure_days(first, first).await.unwrap();
    let lines = day_lines("2026-12-20", 3);
    hot.writer().insert(&lines).await.unwrap();
    let expected: u64 = lines.iter().map(|line| line.text.len() as u64 + 1).sum();

    let sizes = hot.maintenance().family_sizes().await.unwrap();

    let counted: Vec<_> = sizes
        .iter()
        .map(|(name, count)| (name, count.bytes, count.records))
        .collect();
    assert_eq!(counted.len(), 1);
    assert_eq!((counted[0].1, counted[0].2), (expected, 3));
}

/// An encrypted attachment in a store of local files, and the settings that name it.
struct Stored {
    _directory: tempfile::TempDir,
    lookup: std::collections::BTreeMap<&'static str, String>,
    envelope: String,
    object: Uuid,
}

async fn stored(plain: &'static [u8]) -> Stored {
    let directory = tempfile::tempdir().unwrap();
    let key = directory.path().join("attachment-key");
    std::fs::write(&key, [4u8; 32]).unwrap();
    std::fs::create_dir(directory.path().join("blobs")).unwrap();
    let url = url::Url::from_directory_path(directory.path().join("blobs")).unwrap();
    let lookup = std::collections::BTreeMap::from([
        ("PUSH_ATTACHMENT_STORE_URL", url.to_string()),
        ("PUSH_ATTACHMENT_KEY_PROVIDER", "local".to_string()),
        (
            "PUSH_ATTACHMENT_KEY_FILE",
            key.to_str().unwrap().to_string(),
        ),
    ]);
    let named = |name: &str| lookup.get(name).cloned();
    let blobs = push_blob::config::BlobConfig::from_lookup(&named)
        .unwrap()
        .build()
        .await
        .unwrap();
    let keys = push_blob::keys::LocalKeyWrapper::from_files(&key, None).unwrap();
    let encrypted =
        push_blob::encryption::EncryptedBlobStore::new(Arc::new(blobs), Arc::new(keys), 16)
            .unwrap();
    let object = Uuid::now_v7();
    let body = Box::pin(futures_util::stream::once(async {
        Ok(bytes::Bytes::from_static(plain))
    }));
    let size = plain.len() as u64;
    let envelope = encrypted
        .put(push_domain::AttachmentId(object), body, size, size)
        .await
        .unwrap();
    Stored {
        _directory: directory,
        lookup,
        envelope: serde_json::to_string(&envelope).unwrap(),
        object,
    }
}

#[tokio::test]
async fn the_copy_job_copies_a_queued_attachment_and_its_export_opens_it() {
    use push_audit::Hash;
    use push_audit_svc::attachments::keys::CopyKeys;
    use push_audit_svc::attachments::open::{Found, open_copy};
    use push_audit_svc::attachments::run::CopyLoop;
    use sha2::{Digest, Sha256};

    const PLAIN: &[u8] = b"an attachment that is longer than one segment";
    let world = World::new().await;
    let memory = crate::common::memory();
    let attachment = stored(PLAIN).await;
    let sha256 = Sha256::digest(PLAIN).to_vec();
    sqlx::query(
        "INSERT INTO messaging.audit_attachment_copy \
         (object_id, attachment_id, subject, day, envelope, sha256, queued_at, next_attempt) \
         VALUES ($1, $1, $2, '2026-12-20', $3, $4, now(), now())",
    )
    .bind(attachment.object)
    .bind(Uuid::from_u128(5))
    .bind(&attachment.envelope)
    .bind(&sha256)
    .execute(&world.owner)
    .await
    .unwrap();
    let named = |name: &str| attachment.lookup.get(name).cloned();
    let trail = Trail::of(&AuditConfig::default());
    let copying = CopyLoop::open(&named, &memory.stores, None, trail)
        .await
        .unwrap()
        .expect("an attachment store is set");
    let shutdown = tokio_util::sync::CancellationToken::new();

    copying.start(Connector::from_options(world.drain_options()), &shutdown);
    for _ in 0..100 {
        if rows(&world).await == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    shutdown.cancel();

    assert_eq!(
        rows(&world).await,
        0,
        "the row goes once the copy is locked in"
    );
    let name = format!("attachments/2026-12-20/{}", attachment.object);
    let keys = CopyKeys::new(memory.stores.keys.clone(), None);
    let digest: [u8; 32] = sha256.as_slice().try_into().unwrap();
    let found = open_copy(&memory.stores.locked, &keys, &name, Hash(digest))
        .await
        .unwrap();
    assert_eq!(found, Found::Bytes(PLAIN.to_vec()));
}
