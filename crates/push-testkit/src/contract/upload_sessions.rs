//! Resumable upload sessions: what an open session holds against the storage limit, the chunks
//! it takes in order, and what closing, expiring and completing it leaves behind.

use chrono::{DateTime, TimeDelta, Utc};
use push_domain::attachments::BlobRecord;
use push_domain::{
    Attachment, AttachmentFileStore, AttachmentId, AttachmentKind, AttachmentStore, ChunkRetries,
    DomainError, FileMeta, FileUpload, SessionLimits, StorageLimit, StorageQuota, Store, Tx,
    UploadChunk, UploadSession, UploadSessionId, UploadSessionStore, UserId,
};

use super::attachments::{roomy, upload};
use super::{add_users, start};
use crate::{Backend, Case, case_list};

const CHUNK: u64 = 10;
const RETRIES: ChunkRetries = ChunkRetries(2);

fn limits(max_open: u32, bytes_per_user: u64) -> SessionLimits {
    SessionLimits {
        max_open,
        uploads_per_hour: 1000,
        max_file_bytes: 0,
        storage: StorageQuota {
            bytes_per_user,
            file_bytes_per_day: 0,
        },
    }
}

fn session(user: UserId, declared_size: u64, expires_at: DateTime<Utc>) -> UploadSession {
    UploadSession {
        id: UploadSessionId::new(),
        user,
        declared_size,
        sha256: vec![5; 32],
        chunk_size: CHUNK,
        file_name: "report.pdf".into(),
        declared_type: "application/pdf".into(),
        expires_at,
    }
}

async fn open<S: Store>(store: &S, user: UserId, size: u64) -> UploadSession {
    let open = session(user, size, start() + TimeDelta::hours(24));
    store
        .open_session(open.clone(), limits(4, 0), start())
        .await
        .unwrap();
    open
}

fn chunk(index: u32, size: u64) -> UploadChunk {
    UploadChunk {
        index,
        size,
        sha256: vec![index as u8; 32],
        blob: BlobRecord::postgres(AttachmentId::new()),
    }
}

/// Stores `chunk` as the next one of the session; whether the store took it.
async fn stage<S: Store>(store: &S, id: UploadSessionId, chunk: UploadChunk) -> bool {
    store.reserve_blob(chunk.blob.object_id).await.unwrap();
    store.add_chunk(id, chunk, RETRIES, start()).await.unwrap()
}

/// The objects queued for deletion, as the sweep claims them once they are due.
async fn queued<S: Store>(store: &S) -> Vec<AttachmentId> {
    let due = Utc::now() + TimeDelta::days(1);
    let mut ids: Vec<_> = store
        .claim_blob_deletions(due, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|deletion| deletion.object_id)
        .collect();
    ids.sort();
    ids
}

async fn an_open_session_counts_against_the_storage_of_its_user<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    let first = open(&store, alice, 25).await;
    open(&store, bob, 7).await;

    assert_eq!(store.storage_used(alice).await, Ok(25));
    assert_eq!(store.storage_used(bob).await, Ok(7));
    assert!(store.close_session(first.id).await.unwrap());
    assert_eq!(store.storage_used(alice).await, Ok(0));
}

async fn a_session_over_the_storage_limit_is_refused_with_the_remaining_bytes<B: Backend>(
    backend: &B,
) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let day = start() + TimeDelta::hours(24);
    let first = session(alice, 30, day);
    store
        .open_session(first, limits(4, 50), start())
        .await
        .unwrap();

    let refused = store
        .open_session(session(alice, 21, day), limits(4, 50), start())
        .await;
    assert_eq!(
        refused,
        Err(DomainError::StorageExceeded {
            limit: StorageLimit::Total,
            remaining: 20
        })
    );
    let fits = session(alice, 20, day);
    store
        .open_session(fits, limits(4, 50), start())
        .await
        .unwrap();
}

async fn a_user_holds_at_most_the_open_sessions_allowed<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    let day = start() + TimeDelta::hours(24);
    for _ in 0..2 {
        let open = session(alice, 5, day);
        store
            .open_session(open, limits(2, 0), start())
            .await
            .unwrap();
    }

    let third = store
        .open_session(session(alice, 5, day), limits(2, 0), start())
        .await;
    assert!(matches!(third, Err(DomainError::RateLimited { .. })));
    let other = session(bob, 5, day);
    store
        .open_session(other, limits(2, 0), start())
        .await
        .unwrap();
}

async fn chunks_are_taken_in_order_and_listed_with_their_session<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let open = open(&store, alice, 25).await;
    let (first, second) = (chunk(0, CHUNK), chunk(1, CHUNK));

    assert!(stage(&store, open.id, first.clone()).await);
    assert!(!stage(&store, open.id, chunk(0, CHUNK)).await, "taken");
    assert!(!stage(&store, open.id, chunk(2, 5)).await, "a gap");
    assert!(stage(&store, open.id, second.clone()).await);

    let (found, chunks) = store.upload_session(open.id).await.unwrap().unwrap();
    assert_eq!(found, open);
    assert_eq!(chunks, vec![first, second]);
    assert_eq!(store.upload_session(UploadSessionId::new()).await, Ok(None));
    let gone = store
        .add_chunk(UploadSessionId::new(), chunk(0, 5), RETRIES, start())
        .await;
    assert_eq!(gone, Ok(false));
}

async fn closing_a_session_queues_its_chunks_and_releases_its_bytes<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let open = open(&store, alice, 25).await;
    let (first, second) = (chunk(0, CHUNK), chunk(1, CHUNK));
    stage(&store, open.id, first.clone()).await;
    stage(&store, open.id, second.clone()).await;

    assert_eq!(store.close_session(open.id).await, Ok(true));
    assert_eq!(store.close_session(open.id).await, Ok(false));
    assert_eq!(store.upload_session(open.id).await, Ok(None));
    assert_eq!(store.storage_used(alice).await, Ok(0));
    let mut expected = vec![first.blob.object_id, second.blob.object_id];
    expected.sort();
    assert_eq!(queued(&store).await, expected);
}

async fn expiring_sessions_closes_only_the_expired_ones<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let soon = session(alice, 25, start() + TimeDelta::hours(1));
    let later = session(alice, 12, start() + TimeDelta::hours(3));
    for open in [&soon, &later] {
        let opened = store
            .open_session(open.clone(), limits(4, 0), start())
            .await;
        assert_eq!(opened, Ok(()));
    }
    let staged = chunk(0, CHUNK);
    stage(&store, soon.id, staged.clone()).await;

    let swept = store.expire_sessions(start() + TimeDelta::hours(2)).await;
    assert_eq!(swept, Ok(1));
    assert_eq!(store.upload_session(soon.id).await, Ok(None));
    assert!(store.upload_session(later.id).await.unwrap().is_some());
    assert_eq!(store.storage_used(alice).await, Ok(12));
    assert_eq!(queued(&store).await, vec![staged.blob.object_id]);
    let again = store.expire_sessions(start() + TimeDelta::hours(2)).await;
    assert_eq!(again, Ok(0));
}

async fn a_staged_chunk_is_not_an_orphan_while_its_session_is_open<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let open = open(&store, alice, 25).await;
    let staged = chunk(0, CHUNK);
    stage(&store, open.id, staged.clone()).await;
    let id = staged.blob.object_id;

    assert_eq!(store.blob_referenced(id).await, Ok(true));
    assert_eq!(store.claim_orphan(id).await, Ok(false));
    store.close_session(open.id).await.unwrap();
    // Closed, its object waits in the deletion queue, which also keeps repair away.
    assert_eq!(store.claim_orphan(id).await, Ok(false));
}

/// The final file of `size` bytes for a completed session of `user`.
async fn finished<S: Store>(
    store: &S,
    user: UserId,
    size: u64,
    session: Option<UploadSessionId>,
) -> FileUpload {
    let attachment = Attachment {
        size,
        ..upload(user, start())
    };
    store.reserve_blob(attachment.id).await.unwrap();
    FileUpload {
        blob: BlobRecord::postgres(attachment.id),
        attachment,
        meta: FileMeta {
            kind: AttachmentKind::File,
            file_name: "report.pdf".into(),
            ..FileMeta::default()
        },
        storage: StorageQuota {
            bytes_per_user: 25,
            file_bytes_per_day: 0,
        },
        max_file_bytes: 25,
        session,
    }
}

async fn completing_a_session_stores_the_file_and_closes_it<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let open = open(&store, alice, 25).await;
    let staged = chunk(0, CHUNK);
    stage(&store, open.id, staged.clone()).await;

    // The session's own 25 bytes do not count twice against the limit of 25.
    let file = finished(&store, alice, 25, Some(open.id)).await;
    let id = file.attachment.id;
    store.put_file(file, &roomy(), 25, start()).await.unwrap();

    assert_eq!(store.upload_session(open.id).await, Ok(None));
    assert_eq!(store.storage_used(alice).await, Ok(25));
    assert!(store.get(id).await.unwrap().is_some());
    assert_eq!(queued(&store).await, vec![staged.blob.object_id]);
}

async fn a_refused_completion_leaves_the_session_open<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    let open = open(&store, alice, 25).await;

    let theirs = finished(&store, bob, 25, Some(open.id)).await;
    let refused = store.put_file(theirs, &roomy(), 25, start()).await;
    assert_eq!(refused, Err(DomainError::TargetNotFound));
    let missing = finished(&store, alice, 25, Some(UploadSessionId::new())).await;
    let refused = store.put_file(missing, &roomy(), 25, start()).await;
    assert_eq!(refused, Err(DomainError::TargetNotFound));
    let over = finished(&store, alice, 26, Some(open.id)).await;
    let refused = store.put_file(over, &roomy(), 26, start()).await;
    assert!(matches!(refused, Err(DomainError::StorageExceeded { .. })));

    assert!(store.upload_session(open.id).await.unwrap().is_some());
    assert_eq!(store.storage_used(alice).await, Ok(25));
}

async fn a_chunk_added_beside_a_close_is_queued_for_deletion<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    for _ in 0..100 {
        let open = open(&store, alice, 25).await;
        let staged = chunk(0, CHUNK);
        store.reserve_blob(staged.blob.object_id).await.unwrap();
        let (adding, closing) = (store.clone(), store.clone());
        let id = open.id;
        let object = staged.blob.object_id;
        let add = tokio::spawn(async move {
            adding
                .add_chunk(id, staged, RETRIES, start())
                .await
                .unwrap()
        });
        let close = tokio::spawn(async move { closing.close_session(id).await.unwrap() });
        let (added, closed) = (add.await.unwrap(), close.await.unwrap());

        assert!(closed);
        // A chunk that was added never leaks: its object waits in the deletion queue.
        assert_eq!(queued(&store).await.contains(&object), added);
        assert_eq!(store.upload_session(id).await, Ok(None));
    }
}

async fn deleting_a_user_closes_their_sessions<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    let theirs = open(&store, alice, 25).await;
    let kept = open(&store, bob, 25).await;
    let staged = chunk(0, CHUNK);
    stage(&store, theirs.id, staged.clone()).await;

    let mut tx = store.begin().await.unwrap();
    tx.delete_user_attachments(alice).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(store.upload_session(theirs.id).await, Ok(None));
    assert!(store.upload_session(kept.id).await.unwrap().is_some());
    assert_eq!(queued(&store).await, vec![staged.blob.object_id]);
    assert_eq!(counted(&store, alice).await, (0, 0));
}

/// What counts toward the limits of a user: `(uploads of the hour, file bytes of the day)`.
async fn counted<S: Store>(store: &S, user: UserId) -> (u32, u64) {
    let usage = store.quota_usage(user, start()).await.unwrap();
    (usage.uploads_last_hour, usage.file_bytes_last_day)
}

async fn a_session_counts_as_one_upload_and_its_chunks_as_they_come<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let given_up = open(&store, alice, 25).await;
    assert_eq!(counted(&store, alice).await, (1, 0));
    stage(&store, given_up.id, chunk(0, CHUNK)).await;
    store.close_session(given_up.id).await.unwrap();
    assert_eq!(counted(&store, alice).await, (1, 10));

    let whole = open(&store, alice, 15).await;
    stage(&store, whole.id, chunk(0, CHUNK)).await;
    stage(&store, whole.id, chunk(1, 5)).await;
    let file = finished(&store, alice, 15, Some(whole.id)).await;
    store.put_file(file, &roomy(), 15, start()).await.unwrap();

    assert_eq!(counted(&store, alice).await, (2, 25));
}

async fn a_session_over_the_uploads_of_the_hour_or_the_bytes_of_the_day_is_refused<B: Backend>(
    backend: &B,
) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let first = open(&store, alice, 25).await;
    stage(&store, first.id, chunk(0, CHUNK)).await;
    let day = start() + TimeDelta::hours(24);
    let next = |limits| store.open_session(session(alice, 21, day), limits, start());

    let hour = SessionLimits {
        uploads_per_hour: 1,
        ..limits(4, 0)
    };
    let an_hour = DomainError::RateLimited {
        retry_after_s: 3600,
    };
    assert_eq!(next(hour).await, Err(an_hour));
    let mut bytes = limits(4, 0);
    bytes.storage.file_bytes_per_day = 30;
    let twenty_left = DomainError::StorageExceeded {
        limit: StorageLimit::FileDay,
        remaining: 20,
    };
    assert_eq!(next(bytes).await, Err(twenty_left));
    bytes.storage.file_bytes_per_day = 31;
    assert_eq!(next(bytes).await, Ok(()));
}

async fn a_stored_chunk_makes_its_earlier_tries_good_as_far_as_allowed<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let open = open(&store, alice, 25).await;
    for _ in 0..2 {
        store.note_try(open.id, alice, 9, start()).await.unwrap();
    }
    assert_eq!(store.tried_bytes(open.id, start()).await, Ok(18));
    assert_eq!(counted(&store, alice).await, (1, 18));

    stage(&store, open.id, chunk(0, CHUNK)).await;
    assert_eq!(store.tried_bytes(open.id, start()).await, Ok(0));
    assert_eq!(counted(&store, alice).await, (1, 10));
    // Two tries of a chunk of 10 bytes are forgiven, the other 7 bytes are not.
    for _ in 0..3 {
        store.note_try(open.id, alice, 9, start()).await.unwrap();
    }
    stage(&store, open.id, chunk(1, CHUNK)).await;
    assert_eq!(counted(&store, alice).await, (1, 27));
}

async fn a_try_counts_when_its_session_is_gone_but_not_for_a_deleted_account<B: Backend>(
    backend: &B,
) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let open = open(&store, alice, 25).await;
    store.close_session(open.id).await.unwrap();

    store.note_try(open.id, alice, 9, start()).await.unwrap();

    assert_eq!(counted(&store, alice).await, (1, 9));
    let mut tx = store.begin().await.unwrap();
    tx.delete_user_attachments(alice).await.unwrap();
    tx.mark_user_deleted(alice, start()).await.unwrap();
    tx.commit().await.unwrap();
    store.note_try(open.id, alice, 9, start()).await.unwrap();
    assert_eq!(counted(&store, alice).await, (0, 0));
}

async fn a_refused_upload_counts_by_its_kind<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    for (kind, bytes) in [(AttachmentKind::File, 7), (AttachmentKind::Image, 5)] {
        store
            .note_refused(alice, kind, bytes, start())
            .await
            .unwrap();
    }

    let usage = store.quota_usage(alice, start()).await.unwrap();
    assert_eq!((usage.uploads_last_hour, usage.bytes_last_day), (2, 5));
    assert_eq!(usage.file_bytes_last_day, 7);
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_chunk_added_beside_a_close_is_queued_for_deletion,
        an_open_session_counts_against_the_storage_of_its_user,
        a_session_over_the_storage_limit_is_refused_with_the_remaining_bytes,
        a_user_holds_at_most_the_open_sessions_allowed,
        chunks_are_taken_in_order_and_listed_with_their_session,
        closing_a_session_queues_its_chunks_and_releases_its_bytes,
        expiring_sessions_closes_only_the_expired_ones,
        a_staged_chunk_is_not_an_orphan_while_its_session_is_open,
        completing_a_session_stores_the_file_and_closes_it,
        a_refused_completion_leaves_the_session_open,
        deleting_a_user_closes_their_sessions,
        a_session_counts_as_one_upload_and_its_chunks_as_they_come,
        a_session_over_the_uploads_of_the_hour_or_the_bytes_of_the_day_is_refused,
        a_stored_chunk_makes_its_earlier_tries_good_as_far_as_allowed,
        a_refused_upload_counts_by_its_kind,
        a_try_counts_when_its_session_is_gone_but_not_for_a_deleted_account,
    ]
}
