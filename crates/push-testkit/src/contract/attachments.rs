//! Attachments (spec 2026-12-09 image attachments §3): upload metadata, the claim
//! by a message, the deletes, garbage collection and the upload quota log.

use chrono::{DateTime, TimeDelta, Utc};
use push_domain::attachments::BlobRecord;
use push_domain::audit::AuditTx;
use push_domain::{
    Attachment, AttachmentId, AttachmentStore, ConversationId, DomainError, GcReport, MessageId,
    Quota, QuotaUsage, Store, Tx, UserId, ValidationError,
};

use super::{add_users, start};
use crate::{Backend, Case, case_list};

/// A generous quota, for tests that are not about quotas.
pub(super) fn roomy() -> Quota {
    Quota {
        uploads_per_hour: 1_000,
        bytes_per_day: 1 << 40,
    }
}

/// An unclaimed upload of `uploader` created at `created_at`.
pub(super) fn upload(uploader: UserId, created_at: DateTime<Utc>) -> Attachment {
    Attachment {
        id: AttachmentId::new(),
        uploader,
        conversation: None,
        message: None,
        ordinal: 0,
        media_type: "image/png".into(),
        size: 3,
        width: 640,
        height: 480,
        sha256: vec![7; 32],
        thumbnail: b"thumb".to_vec(),
        created_at,
        claimed_at: None,
        file: push_domain::FileMeta::default(),
    }
}

pub(super) async fn publish<S: Store>(
    store: &S,
    attachment: Attachment,
    quota: &Quota,
    received: u64,
    now: DateTime<Utc>,
) -> push_domain::DomainResult<()> {
    store.reserve_blob(attachment.id).await?;
    store
        .put(
            attachment.clone(),
            BlobRecord::postgres(attachment.id),
            quota,
            received,
            now,
        )
        .await
}

/// Stores metadata for an upload of `uploader` created at `at`.
async fn put<S: Store>(store: &S, uploader: UserId, at: DateTime<Utc>) -> Attachment {
    let attachment = upload(uploader, at);
    publish(store, attachment.clone(), &roomy(), 3, at)
        .await
        .unwrap();
    attachment
}

fn invalid(message: &'static str) -> DomainError {
    DomainError::Invalid(ValidationError::Attachment(message))
}

/// Claims `ids` for a new message of a new conversation at [`start`], and commits.
pub(super) async fn claim<S: Store>(
    store: &S,
    ids: &[AttachmentId],
    uploader: UserId,
) -> (ConversationId, MessageId, Vec<Attachment>) {
    let (conversation, message) = (ConversationId::new(), MessageId::new());
    let mut tx = store.begin().await.unwrap();
    let claimed = tx
        .claim_attachments(ids, uploader, conversation, message, start())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (conversation, message, claimed)
}

/// The error of claiming `ids` at `now`; the transaction is rolled back.
async fn refused_claim<S: Store>(
    store: &S,
    ids: &[AttachmentId],
    uploader: UserId,
    now: DateTime<Utc>,
) -> DomainError {
    let mut tx = store.begin().await.unwrap();
    let error = tx
        .claim_attachments(ids, uploader, ConversationId::new(), MessageId::new(), now)
        .await
        .unwrap_err();
    drop(tx);
    error
}

async fn attachments_of<S: Store>(store: &S, messages: &[MessageId]) -> Vec<Attachment> {
    let mut tx = store.begin().await.unwrap();
    let found = tx.attachments_of(messages).await.unwrap();
    tx.rollback().await.unwrap();
    found
}

async fn an_upload_is_stored_read_and_deleted<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let stored = put(&store, alice, start()).await;

    assert_eq!(store.get(stored.id).await, Ok(Some(stored.clone())));
    assert_eq!(
        store.blob_record(stored.id).await,
        Ok(Some(BlobRecord::postgres(stored.id)))
    );
    assert_eq!(store.get(AttachmentId::new()).await, Ok(None));
    assert_eq!(store.blob_record(AttachmentId::new()).await, Ok(None));

    store.delete(stored.id).await.unwrap();
    assert_eq!(store.get(stored.id).await, Ok(None));
    assert_eq!(store.blob_record(stored.id).await, Ok(None));
    store.delete(stored.id).await.unwrap();
}

async fn an_upload_of_an_unknown_user_is_refused<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let stranger = upload(UserId::new(), start());
    assert!(matches!(
        publish(&store, stranger.clone(), &roomy(), 1, start()).await,
        Err(DomainError::Store(_))
    ));
    assert_eq!(store.get(stranger.id).await, Ok(None));
}

/// A claim sets the message, the conversation, the time and each upload's position in
/// the claim; a second claim of the same upload is refused.
async fn an_upload_is_claimed_once<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let first = put(&store, alice, start() - TimeDelta::hours(1)).await;
    let second = put(&store, alice, start() - TimeDelta::hours(1)).await;

    let (conversation, message, claimed) = claim(&store, &[second.id, first.id], alice).await;
    let expected = |attachment: &Attachment, ordinal: i16| Attachment {
        conversation: Some(conversation),
        message: Some(message),
        ordinal,
        claimed_at: Some(start()),
        file: push_domain::FileMeta::default(),
        ..attachment.clone()
    };
    let both = vec![expected(&second, 0), expected(&first, 1)];
    assert_eq!(claimed, both);
    assert_eq!(store.get(first.id).await, Ok(Some(both[1].clone())));
    assert_eq!(attachments_of(&store, &[message]).await, both);

    assert_eq!(
        refused_claim(&store, &[first.id], alice, start()).await,
        invalid("already used")
    );
    assert_eq!(attachments_of(&store, &[message]).await, both);
}

async fn a_claim_of_another_users_upload_is_refused<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    let mine = put(&store, bob, start()).await;
    let theirs = put(&store, alice, start()).await;

    assert_eq!(
        refused_claim(&store, &[mine.id, theirs.id], bob, start()).await,
        invalid("not your upload")
    );
    // The failed claim changed nothing, not even the upload that passed.
    assert_eq!(store.get(mine.id).await, Ok(Some(mine)));
    assert_eq!(store.get(theirs.id).await, Ok(Some(theirs)));
}

async fn a_claim_of_an_unknown_upload_is_refused<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    assert_eq!(
        refused_claim(&store, &[AttachmentId::new()], alice, start()).await,
        invalid("unknown attachment")
    );
}

/// An upload expires 24 hours after it was created.
async fn a_claim_of_an_expired_upload_is_refused<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let old = put(&store, alice, start() - TimeDelta::hours(25)).await;
    let day = put(&store, alice, start() - TimeDelta::hours(24)).await;
    let young = put(&store, alice, start() - TimeDelta::hours(23)).await;

    assert_eq!(
        refused_claim(&store, &[old.id], alice, start()).await,
        invalid("expired")
    );
    assert_eq!(
        refused_claim(&store, &[day.id], alice, start()).await,
        invalid("expired")
    );
    let (_, _, claimed) = claim(&store, &[young.id], alice).await;
    assert_eq!(claimed.len(), 1);
}

async fn attachments_are_listed_by_message_then_position<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let mut uploads = Vec::new();
    for _ in 0..5 {
        uploads.push(put(&store, alice, start()).await);
    }
    let unclaimed = &uploads[4];
    let (_, first, first_claimed) = claim(&store, &[uploads[2].id, uploads[0].id], alice).await;
    let (_, second, second_claimed) = claim(&store, &[uploads[3].id, uploads[1].id], alice).await;

    let mut expected = [(first, first_claimed), (second, second_claimed)];
    expected.sort_by_key(|(message, _)| *message);
    let expected: Vec<Attachment> = expected.into_iter().flat_map(|(_, list)| list).collect();
    assert_eq!(attachments_of(&store, &[second, first]).await, expected);
    assert!(
        !attachments_of(&store, &[first, second])
            .await
            .iter()
            .any(|attachment| attachment.id == unclaimed.id)
    );
    assert!(attachments_of(&store, &[MessageId::new()]).await.is_empty());
    assert!(attachments_of(&store, &[]).await.is_empty());
}

async fn deleting_a_messages_attachments_keeps_the_others<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let (gone, kept) = (
        put(&store, alice, start()).await,
        put(&store, alice, start()).await,
    );
    let (_, message, _) = claim(&store, &[gone.id], alice).await;
    let (_, other, other_claimed) = claim(&store, &[kept.id], alice).await;

    let mut tx = store.begin().await.unwrap();
    tx.delete_message_attachments(message).await.unwrap();
    tx.delete_message_attachments(MessageId::new())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(attachments_of(&store, &[message]).await.is_empty());
    assert_eq!(store.get(gone.id).await, Ok(None));
    assert_eq!(store.blob_record(gone.id).await, Ok(None));
    assert_eq!(attachments_of(&store, &[other]).await, other_claimed);
}

/// Unclaimed uploads go 24 hours after they were created; claimed ones stay.
async fn garbage_collection_deletes_expired_unclaimed_uploads<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let expired = put(&store, alice, start() - TimeDelta::hours(25)).await;
    let young = put(&store, alice, start() - TimeDelta::hours(23)).await;
    let claimed = put(&store, alice, start() - TimeDelta::hours(23)).await;
    claim(&store, &[claimed.id], alice).await;

    let later = start() + TimeDelta::hours(2);
    let report = store.collect_garbage(later).await.unwrap();
    assert_eq!(report.uploads, 2);
    assert_eq!(store.get(expired.id).await, Ok(None));
    assert_eq!(store.blob_record(expired.id).await, Ok(None));
    assert_eq!(store.get(young.id).await, Ok(None));
    assert!(store.get(claimed.id).await.unwrap().is_some());
    assert_eq!(
        store.blob_record(claimed.id).await,
        Ok(Some(BlobRecord::postgres(claimed.id)))
    );

    let fresh = put(&store, alice, later).await;
    assert_eq!(store.collect_garbage(later).await.unwrap().uploads, 0);
    assert!(store.get(fresh.id).await.unwrap().is_some());
}

/// The upload log keeps the last 24 hours.
async fn garbage_collection_drops_old_quota_rows<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    for hours in [30, 25, 1] {
        put(&store, alice, start() - TimeDelta::hours(hours)).await;
    }

    assert_eq!(
        store.collect_garbage(start()).await,
        Ok(GcReport {
            uploads: 2,
            log_rows: 2
        })
    );
    // Nothing older than a day counts anyway: the usage is the same, from the one row left.
    let usage = store.quota_usage(alice, start()).await.unwrap();
    assert_eq!(usage.day_log, [(start() - TimeDelta::hours(1), 3)]);
    assert_eq!(store.collect_garbage(start()).await.unwrap().log_rows, 0);
}

async fn deleting_a_users_attachments_removes_their_uploads_and_log<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    let unclaimed = put(&store, alice, start()).await;
    let claimed = put(&store, alice, start()).await;
    let (_, message, _) = claim(&store, &[claimed.id], alice).await;
    let bobs = put(&store, bob, start()).await;

    let mut tx = store.begin().await.unwrap();
    tx.delete_user_attachments(alice).await.unwrap();
    tx.commit().await.unwrap();
    for gone in [&unclaimed, &claimed] {
        assert_eq!(store.get(gone.id).await, Ok(None));
        assert_eq!(store.blob_record(gone.id).await, Ok(None));
    }
    assert!(attachments_of(&store, &[message]).await.is_empty());
    assert_eq!(
        store.quota_usage(alice, start()).await,
        Ok(QuotaUsage::default())
    );
    assert_eq!(store.get(bobs.id).await, Ok(Some(bobs)));
    assert_eq!(
        store
            .quota_usage(bob, start())
            .await
            .unwrap()
            .uploads_last_hour,
        1
    );
}

/// The usage counts uploads after `now - 1 h` and bytes after `now - 24 h`, from the log of
/// received bytes, which deleting an upload does not change.
async fn the_quota_usage_counts_recent_uploads<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    let log = [
        (TimeDelta::hours(25), 1_000),
        (TimeDelta::hours(2), 100),
        (TimeDelta::minutes(30), 200),
        (TimeDelta::minutes(10), 300),
    ];
    for (ago, received) in log {
        let at = start() - ago;
        let attachment = upload(alice, at);
        publish(&store, attachment.clone(), &roomy(), received, at)
            .await
            .unwrap();
        store.delete(attachment.id).await.unwrap();
    }
    put(&store, bob, start()).await;

    assert_eq!(
        store.quota_usage(alice, start()).await,
        Ok(QuotaUsage {
            uploads_last_hour: 2,
            oldest_upload_in_hour: Some(start() - TimeDelta::minutes(30)),
            bytes_last_day: 600,
            file_bytes_last_day: 0,
            day_log: vec![
                (start() - TimeDelta::hours(2), 100),
                (start() - TimeDelta::minutes(30), 200),
                (start() - TimeDelta::minutes(10), 300),
            ],
        })
    );
    assert_eq!(
        store.quota_usage(UserId::new(), start()).await,
        Ok(QuotaUsage::default())
    );
}

/// An upload over either quota is refused with the time until it would fit, and stores
/// nothing.
async fn an_upload_over_quota_is_refused<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let quota = Quota {
        uploads_per_hour: 2,
        bytes_per_day: 1_000,
    };
    for (minutes, received) in [(40, 300), (20, 300)] {
        let at = start() - TimeDelta::minutes(minutes);
        publish(&store, upload(alice, at), &quota, received, at)
            .await
            .unwrap();
    }

    let third = upload(alice, start());
    store.reserve_blob(third.id).await.unwrap();
    assert_eq!(
        store
            .put(
                third.clone(),
                BlobRecord::postgres(third.id),
                &quota,
                1,
                start()
            )
            .await,
        Err(DomainError::RateLimited {
            retry_after_s: 20 * 60
        })
    );
    let roomier = Quota {
        uploads_per_hour: 10,
        ..quota
    };
    assert_eq!(
        store
            .put(
                third.clone(),
                BlobRecord::postgres(third.id),
                &roomier,
                500,
                start()
            )
            .await,
        Err(DomainError::RateLimited {
            retry_after_s: 23 * 3600 + 20 * 60
        })
    );
    assert_eq!(store.get(third.id).await, Ok(None));
    assert_eq!(
        store
            .quota_usage(alice, start())
            .await
            .unwrap()
            .uploads_last_hour,
        2
    );
    store
        .put(
            third.clone(),
            BlobRecord::postgres(third.id),
            &roomier,
            400,
            start(),
        )
        .await
        .unwrap();
    assert!(store.get(third.id).await.unwrap().is_some());
}

/// An upload racing the uploader's account deletion: once the user is marked deleted,
/// nothing more is stored for them.
async fn an_upload_of_a_deleted_user_is_refused<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let mut tx = store.begin().await.unwrap();
    assert!(tx.mark_user_deleted(alice, start()).await.unwrap());
    tx.commit().await.unwrap();

    let late = upload(alice, start());
    assert_eq!(
        publish(&store, late.clone(), &roomy(), 1, start()).await,
        Err(DomainError::UnknownDevice)
    );
    assert_eq!(store.get(late.id).await, Ok(None));
    assert_eq!(
        store.quota_usage(alice, start()).await,
        Ok(QuotaUsage::default())
    );
}

/// Two uploads at once for the last slot of the hour: exactly one is stored.
async fn concurrent_uploads_for_the_last_slot_store_one<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let quota = Quota {
        uploads_per_hour: 2,
        bytes_per_day: 1 << 40,
    };
    publish(&store, upload(alice, start()), &quota, 1, start())
        .await
        .unwrap();

    let racers: Vec<_> = (0..2)
        .map(|_| {
            let store = store.clone();
            tokio::spawn(async move {
                publish(&store, upload(alice, start()), &quota, 1, start()).await
            })
        })
        .collect();
    let mut results = Vec::new();
    for racer in racers {
        results.push(racer.await.unwrap());
    }
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(
        results
            .iter()
            .any(|result| matches!(result, Err(DomainError::RateLimited { .. })))
    );
    assert_eq!(
        store
            .quota_usage(alice, start())
            .await
            .unwrap()
            .uploads_last_hour,
        2
    );
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        external_blob_deletion_is_transactional_and_leased,
        garbage_collection_does_not_outrun_the_attachment_copy,
        only_an_encrypted_object_has_a_copy_to_queue,
        user_delete_and_upload_gc_enqueue_external_blobs,
        blob_reference_switch_is_compare_and_swap,
        repair_fences_late_publication_and_retains_active_writes,
        an_upload_is_stored_read_and_deleted,
        an_upload_of_an_unknown_user_is_refused,
        an_upload_of_a_deleted_user_is_refused,
        concurrent_uploads_for_the_last_slot_store_one,
        an_upload_is_claimed_once,
        a_claim_of_another_users_upload_is_refused,
        a_claim_of_an_unknown_upload_is_refused,
        a_claim_of_an_expired_upload_is_refused,
        attachments_are_listed_by_message_then_position,
        deleting_a_messages_attachments_keeps_the_others,
        garbage_collection_deletes_expired_unclaimed_uploads,
        garbage_collection_drops_old_quota_rows,
        deleting_a_users_attachments_removes_their_uploads_and_log,
        the_quota_usage_counts_recent_uploads,
        an_upload_over_quota_is_refused,
    ]
}

async fn repair_fences_late_publication_and_retains_active_writes<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let active = upload(alice, start());
    store.reserve_blob(active.id).await.unwrap();
    assert!(!store.claim_orphan(active.id).await.unwrap());
    store
        .put(active.clone(), external(active.id), &roomy(), 3, start())
        .await
        .unwrap();
    assert!(!store.claim_orphan(active.id).await.unwrap());
    let orphan = upload(alice, start());
    assert!(store.claim_orphan(orphan.id).await.unwrap());
    assert!(store.reserve_blob(orphan.id).await.is_err());
    assert!(
        store
            .put(orphan.clone(), external(orphan.id), &roomy(), 3, start())
            .await
            .is_err()
    );
    assert!(store.blob_record(orphan.id).await.unwrap().is_none());
    store.finish_orphan(orphan.id).await.unwrap();
}

fn external(id: AttachmentId) -> push_domain::attachments::BlobRecord {
    push_domain::attachments::BlobRecord {
        backend: "object-store".into(),
        object_id: id,
        envelope: Some("encrypted".into()),
    }
}

async fn external_blob_deletion_is_transactional_and_leased<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let attachment = upload(alice, start());
    store.reserve_blob(attachment.id).await.unwrap();
    store
        .put(
            attachment.clone(),
            external(attachment.id),
            &roomy(),
            3,
            start(),
        )
        .await
        .unwrap();
    let (_, message, _) = claim(&store, &[attachment.id], alice).await;
    let mut tx = store.begin().await.unwrap();
    tx.delete_message_attachments(message).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(store.blob_record(attachment.id).await.unwrap().is_some());
    assert!(
        store
            .claim_blob_deletions(start() + TimeDelta::days(1), 10)
            .await
            .unwrap()
            .is_empty()
    );
    let mut tx = store.begin().await.unwrap();
    tx.delete_message_attachments(message).await.unwrap();
    tx.commit().await.unwrap();
    assert!(store.blob_record(attachment.id).await.unwrap().is_none());
    let now = Utc::now() + TimeDelta::days(1);
    let first = store.claim_blob_deletions(now, 10).await.unwrap();
    assert_eq!(first.len(), 1);
    assert!(store.blob_referenced(attachment.id).await.unwrap());
    assert!(
        store
            .claim_blob_deletions(now, 10)
            .await
            .unwrap()
            .is_empty()
    );
    store
        .finish_blob_deletion(first[0].clone(), false, now)
        .await
        .unwrap();
    let second = store
        .claim_blob_deletions(now + TimeDelta::minutes(10), 10)
        .await
        .unwrap();
    assert_eq!(second.len(), 1);
    store
        .finish_blob_deletion(first[0].clone(), true, now)
        .await
        .unwrap();
    assert!(store.blob_referenced(attachment.id).await.unwrap());
    store
        .finish_blob_deletion(second[0].clone(), true, now)
        .await
        .unwrap();
    assert!(!store.blob_referenced(attachment.id).await.unwrap());
}

async fn user_delete_and_upload_gc_enqueue_external_blobs<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let (a, b) = (
        upload(alice, start()),
        upload(alice, start() + TimeDelta::hours(1)),
    );
    for attachment in [&a, &b] {
        store.reserve_blob(attachment.id).await.unwrap();
        store
            .put(
                attachment.clone(),
                external(attachment.id),
                &roomy(),
                3,
                start(),
            )
            .await
            .unwrap();
    }
    store
        .collect_garbage(start() + TimeDelta::hours(24))
        .await
        .unwrap();
    assert!(store.blob_record(a.id).await.unwrap().is_none());
    let mut tx = store.begin().await.unwrap();
    tx.delete_user_attachments(alice).await.unwrap();
    tx.commit().await.unwrap();
    assert!(store.blob_record(b.id).await.unwrap().is_none());
    assert_eq!(
        store
            .claim_blob_deletions(Utc::now() + TimeDelta::days(1), 10)
            .await
            .unwrap()
            .len(),
        2
    );
}

async fn blob_reference_switch_is_compare_and_swap<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let attachment = put(&store, alice, start()).await;
    let old = store.blob_record(attachment.id).await.unwrap().unwrap();
    let new = external(AttachmentId::new());
    store.reserve_blob(new.object_id).await.unwrap();
    assert!(
        store
            .replace_blob(attachment.id, old.clone(), new.clone())
            .await
            .unwrap()
    );
    assert!(
        !store
            .replace_blob(attachment.id, old, external(AttachmentId::new()))
            .await
            .unwrap()
    );
    assert_eq!(
        store.blob_record(attachment.id).await.unwrap(),
        Some(new.clone())
    );
    store.delete(attachment.id).await.unwrap();
    assert!(
        !store
            .replace_blob(attachment.id, new.clone(), new)
            .await
            .unwrap()
    );
}

/// Stores an object-store attachment of `uploader` and claims it for a message.
async fn external_in_message<S: Store>(store: &S, uploader: UserId) -> (Attachment, MessageId) {
    let attachment = upload(uploader, start());
    store.reserve_blob(attachment.id).await.unwrap();
    let record = external(attachment.id);
    store
        .put(attachment.clone(), record, &roomy(), 3, start())
        .await
        .unwrap();
    let (_, message, _) = claim(store, &[attachment.id], uploader).await;
    (attachment, message)
}

/// The audit day of the copies in these tests.
fn copy_day() -> push_audit::record::Day {
    "2026-01-01".parse().unwrap()
}

/// The byte garbage collector leaves an object alone while its copy for the audit trail is
/// queued, however long ago the message was deleted, and takes it once the copy is done.
async fn garbage_collection_does_not_outrun_the_attachment_copy<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let (attachment, message) = external_in_message(&store, alice).await;
    let mut tx = store.begin().await.unwrap();
    assert!(
        tx.queue_attachment_copy(attachment.id, copy_day(), start())
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    tx.delete_message_attachments(message).await.unwrap();
    tx.commit().await.unwrap();

    let later = Utc::now() + TimeDelta::days(30);
    let held = store.claim_blob_deletions(later, 10).await.unwrap();
    let orphan = store.claim_orphan(attachment.id).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    let finished = tx.finish_attachment_copy(attachment.id).await.unwrap();
    tx.commit().await.unwrap();
    let freed = store.claim_blob_deletions(later, 10).await.unwrap();

    assert!(held.is_empty(), "the bytes are collected before the copy");
    assert!(!orphan, "the orphan repair must not take a queued copy");
    assert!(finished);
    assert_eq!(freed.len(), 1);
    assert_eq!(freed[0].object_id, attachment.id);
}

/// A copy is queued once, and only for an object that is encrypted in an object store.
async fn only_an_encrypted_object_has_a_copy_to_queue<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let (encrypted, _) = external_in_message(&store, alice).await;
    let plain = put(&store, alice, start()).await;
    claim(&store, &[plain.id], alice).await;

    let mut tx = store.begin().await.unwrap();
    let first = tx
        .queue_attachment_copy(encrypted.id, copy_day(), start())
        .await
        .unwrap();
    let again = tx
        .queue_attachment_copy(encrypted.id, copy_day(), start())
        .await
        .unwrap();
    let database = tx
        .queue_attachment_copy(plain.id, copy_day(), start())
        .await
        .unwrap();
    let unknown = tx
        .queue_attachment_copy(AttachmentId::new(), copy_day(), start())
        .await
        .unwrap();
    let gone = tx.finish_attachment_copy(encrypted.id).await.unwrap();
    let nothing = tx.finish_attachment_copy(encrypted.id).await.unwrap();
    tx.rollback().await.unwrap();

    assert_eq!((first, again), (true, true));
    assert_eq!((database, unknown), (false, false));
    assert_eq!((gone, nothing), (true, false));
}
