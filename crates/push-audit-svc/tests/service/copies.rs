//! The queue of attachment copies, the sizes of the event families and the access of message-svc
//! to the copy table, against PostgreSQL.

use std::sync::Arc;

use chrono::Utc;
use push_audit::AuditConfig;
use push_audit::record::Day;
use push_audit_svc::Trail;
use push_audit_svc::archive::family_size::FamilySizes;
use push_audit_svc::archive::ledger::Ledger;
use push_audit_svc::attachments::SourceSettings;
use push_audit_svc::attachments::open::Found;
use push_audit_svc::attachments::run::CopyLoop;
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
async fn a_claimed_row_is_due_for_no_other_copier_until_its_lease_ends() {
    let world = World::new().await;
    let id = queued(&world, 8).await;
    let trail = Trail::of(&AuditConfig::default());
    let mut first = PgConnection::connect_with(&world.drain_options())
        .await
        .unwrap();
    let mut second = PgConnection::connect_with(&world.drain_options())
        .await
        .unwrap();
    let mut one = PgCopyQueue {
        connection: &mut first,
        trail: &trail,
    };
    let mut other = PgCopyQueue {
        connection: &mut second,
        trail: &trail,
    };

    let claimed = one.due(10).await.unwrap();
    let rival = other.due(10).await.unwrap();
    sqlx::query(
        "UPDATE messaging.audit_attachment_copy SET next_attempt = now() - interval '1 second' \
         WHERE object_id = $1",
    )
    .bind(id)
    .execute(&world.owner)
    .await
    .unwrap();
    let after_the_lease = other.due(10).await.unwrap();

    assert_eq!(claimed.len(), 1);
    assert!(rival.is_empty(), "a claimed row is not due again");
    assert_eq!(after_the_lease.len(), 1);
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

/// Queues the copy of plain, runs the copy job until the row is gone, and opens the copy as an
/// export does.
async fn copied_and_opened(plain: &'static [u8]) -> Vec<u8> {
    use futures_util::TryStreamExt;
    use push_audit::Hash;
    use push_audit_svc::attachments::keys::CopyKeys;
    use push_audit_svc::attachments::open::open_copy;
    use sha2::{Digest, Sha256};

    let world = World::new().await;
    let memory = crate::common::memory();
    let attachment = stored(plain).await;
    let sha256 = Sha256::digest(plain).to_vec();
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
    let values = attachment.lookup.clone();
    let live: push_audit_svc::attachments::Live = Arc::new(move |name| values.get(name).cloned());
    let settings = SourceSettings::with_live(&named, live).expect("an attachment store is set");
    let copying = CopyLoop::with_settings(settings, &memory.stores, None, trail);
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
    let Found::Plain(opened) = found else {
        panic!("the copy has plain bytes");
    };
    let parts: Vec<bytes::Bytes> = opened.body.try_collect().await.unwrap();
    parts.concat()
}

#[tokio::test]
async fn the_copy_job_copies_a_queued_attachment_and_its_export_opens_it() {
    const PLAIN: &[u8] = b"an attachment that is longer than one segment";

    let found = copied_and_opened(PLAIN).await;

    assert_eq!(found, PLAIN);
}

#[tokio::test]
async fn the_export_opens_the_copy_of_a_file_whose_bytes_are_not_text() {
    static FILE: [u8; 600] = {
        let mut bytes = [0u8; 600];
        let mut index = 0;
        while index < bytes.len() {
            bytes[index] = (index % 251) as u8;
            index += 1;
        }
        bytes
    };

    let found = copied_and_opened(&FILE).await;

    assert_eq!(found, FILE);
}

#[tokio::test]
async fn the_runtime_role_queues_a_copy_inside_the_send_without_reading_the_row() {
    use push_domain::attachments::{Attachment, BlobRecord, Quota};
    use push_domain::audit::AuditTx;
    use push_domain::{AttachmentId, AttachmentStore, Store, Tx, UserId};

    let world = World::new().await;
    let sender = Uuid::from_u128(11);
    sqlx::query("INSERT INTO messaging.known_user (user_id) VALUES ($1)")
        .bind(sender)
        .execute(&world.owner)
        .await
        .unwrap();
    let owner = push_store::PgStore::new(world.owner.clone());
    let id = AttachmentId(Uuid::from_u128(12));
    let attachment = Attachment {
        id,
        uploader: UserId(sender),
        conversation: None,
        message: None,
        ordinal: 0,
        media_type: "image/png".into(),
        size: 3,
        width: 1,
        height: 1,
        sha256: vec![7; 32],
        thumbnail: Vec::new(),
        created_at: Utc::now(),
        claimed_at: None,
        file: push_domain::FileMeta::default(),
    };
    let record = BlobRecord {
        backend: "object-store".into(),
        object_id: id,
        envelope: Some("{}".into()),
    };
    let quota = Quota {
        uploads_per_hour: 100,
        bytes_per_day: 1 << 30,
    };
    owner.reserve_blob(id).await.unwrap();
    owner
        .put(attachment, record, &quota, 3, Utc::now())
        .await
        .unwrap();
    let pool = sqlx::PgPool::connect(&world.runtime_url).await.unwrap();
    let runtime = push_store::PgStore::new(pool);

    let mut tx = runtime.begin().await.unwrap();
    let first = tx
        .queue_attachment_copy(id, day("2026-12-20"), Utc::now())
        .await;
    let again = tx
        .queue_attachment_copy(id, day("2026-12-20"), Utc::now())
        .await;
    tx.commit().await.unwrap();

    assert!(
        first.unwrap(),
        "the send queues the copy under the runtime role"
    );
    assert!(again.unwrap());
    assert_eq!(rows(&world).await, 1);
}

#[tokio::test]
async fn the_status_shows_the_copy_queue_and_the_quota_counts_manifests_and_copies() {
    let world = World::new().await;
    queued(&world, 8).await;
    sqlx::query("UPDATE messaging.audit_attachment_copy SET attempts = 6")
        .execute(&world.owner)
        .await
        .unwrap();
    let archive = TrailStore::new(Arc::new(object_store::memory::InMemory::new()));
    archive.create("days/0/a", vec![0; 10]).await.unwrap();
    archive
        .create("manifests/0/a.json", vec![0; 20])
        .await
        .unwrap();
    archive
        .create("attachments/2026-12-20/x", vec![0; 40])
        .await
        .unwrap();
    archive.create("lock-probe/p", vec![0; 1000]).await.unwrap();
    let connector = Connector::from_options(world.drain_options());
    let sources = PgStatusSources::live(&connector, &archive, None, Backend::Azure);

    let queue = sources.copy_queue().await.unwrap();
    let bytes = sources.archive_bytes().await.unwrap();

    assert_eq!((queue.pending, queue.max_attempts), (1, 6));
    assert!(queue.oldest_queued_at.is_some());
    assert_eq!(bytes, 70);
}

#[tokio::test]
async fn message_svc_cannot_read_the_sizes_of_the_families() {
    let world = World::new().await;
    let mut runtime = PgConnection::connect(&world.runtime_url).await.unwrap();

    let read = sqlx::query("SELECT * FROM messaging.audit_day_family")
        .fetch_all(&mut runtime)
        .await;

    assert!(read.is_err());
}

#[tokio::test]
async fn a_source_that_cannot_open_stops_nothing_until_a_copy_is_due() {
    let world = World::new().await;
    let memory = crate::common::memory();
    let directory = tempfile::tempdir().unwrap();
    let store = url::Url::from_directory_path(directory.path()).unwrap();
    let lookup = std::collections::BTreeMap::from([
        ("PUSH_ATTACHMENT_STORE_URL", store.to_string()),
        ("PUSH_ATTACHMENT_KEY_PROVIDER", "local".to_string()),
        ("PUSH_ATTACHMENT_KEY_FILE", "/no/such/key".to_string()),
    ]);
    let named = |name: &str| lookup.get(name).cloned();
    let trail = Trail::of(&AuditConfig::default());
    let connector = Connector::from_options(world.drain_options());

    let values = lookup.clone();
    let live: push_audit_svc::attachments::Live = Arc::new(move |name| values.get(name).cloned());
    let settings = SourceSettings::with_live(&named, live).expect("settings");
    let copying = CopyLoop::with_settings(settings, &memory.stores, None, trail);
    let idle = copying.once(&connector).await;
    queued(&world, 9).await;
    let blocked = copying.once(&connector).await;

    assert!(idle.is_ok(), "no copy is due, so the source is not opened");
    assert!(blocked.is_err(), "the copy waits for a source that opens");
    assert_eq!(rows(&world).await, 1, "the row stays queued");
    let due: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messaging.audit_attachment_copy WHERE next_attempt <= now()",
    )
    .fetch_one(&world.owner)
    .await
    .unwrap();
    assert_eq!(
        due, 1,
        "the row is due again at the next pass, not after the lease"
    );
}
