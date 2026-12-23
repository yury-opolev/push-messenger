//! File attachments: the file side of an attachment row, the bytes a user stores, and the
//! storage limits checked together with the upload.

use chrono::TimeDelta;
use push_domain::attachments::BlobRecord;
use push_domain::{
    Attachment, AttachmentFileStore, AttachmentId, AttachmentKind, AttachmentStore, DomainError,
    DomainResult, FileMeta, FileUpload, ScanState, StorageLimit, StorageQuota, Store, Tx, UserId,
};

use super::attachments::{claim, roomy, upload};
use super::{add_users, start};
use crate::{Backend, Case, case_list};

const MAX_FILE: u64 = 100;

/// Stores an upload of `size` bytes with `meta`, under `storage`.
pub(super) async fn put_with<S: Store>(
    store: &S,
    uploader: UserId,
    size: u64,
    meta: FileMeta,
    storage: StorageQuota,
) -> DomainResult<Attachment> {
    let at = start();
    let attachment = Attachment {
        size,
        ..upload(uploader, at)
    };
    store.reserve_blob(attachment.id).await?;
    let upload = FileUpload {
        attachment: attachment.clone(),
        blob: BlobRecord::postgres(attachment.id),
        meta,
        storage,
        max_file_bytes: MAX_FILE,
        session: None,
    };
    store.put_file(upload, &roomy(), size, at).await?;
    Ok(attachment)
}

fn unlimited() -> StorageQuota {
    StorageQuota::default()
}

/// Stores an unclaimed image of `size` bytes.
async fn put_sized<S: Store>(store: &S, uploader: UserId, size: u64) -> Attachment {
    put_with(store, uploader, size, FileMeta::default(), unlimited())
        .await
        .unwrap()
}

pub(super) fn report(scan_state: ScanState) -> FileMeta {
    FileMeta {
        kind: AttachmentKind::File,
        file_name: "report.pdf".into(),
        scan_state,
        upload_sha256: Some(vec![9; 32]),
    }
}

async fn storage_used_counts_the_live_bytes_of_one_user<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    assert_eq!(store.storage_used(alice).await, Ok(0));
    put_sized(&store, alice, 10).await;
    let claimed = put_sized(&store, alice, 20).await;
    claim(&store, &[claimed.id], alice).await;
    put_sized(&store, bob, 5).await;

    assert_eq!(store.storage_used(alice).await, Ok(30));
    assert_eq!(store.storage_used(bob).await, Ok(5));
    assert_eq!(store.storage_used(UserId::new()).await, Ok(0));
}

async fn storage_is_released_when_a_message_is_deleted<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let sent = put_sized(&store, alice, 10).await;
    let kept = put_sized(&store, alice, 4).await;
    let (_, message, _) = claim(&store, &[sent.id], alice).await;
    claim(&store, &[kept.id], alice).await;

    let mut tx = store.begin().await.unwrap();
    tx.delete_message_attachments(message).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(store.storage_used(alice).await, Ok(4));
}

async fn storage_is_released_when_the_user_is_deleted<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    put_sized(&store, alice, 10).await;
    let claimed = put_sized(&store, alice, 4).await;
    claim(&store, &[claimed.id], alice).await;

    let mut tx = store.begin().await.unwrap();
    tx.delete_user_attachments(alice).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(store.storage_used(alice).await, Ok(0));
}

async fn storage_is_released_when_an_unclaimed_upload_is_collected<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    put_sized(&store, alice, 10).await;
    let stale = start() + TimeDelta::hours(25);
    store.collect_garbage(stale).await.unwrap();
    assert_eq!(store.storage_used(alice).await, Ok(0));
}

async fn an_upload_over_the_storage_limit_is_refused_with_the_remaining_bytes<B: Backend>(
    backend: &B,
) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    let storage = StorageQuota {
        bytes_per_user: 50,
        file_bytes_per_day: 0,
    };
    put_with(&store, alice, 30, FileMeta::default(), storage)
        .await
        .unwrap();
    put_with(&store, bob, 50, FileMeta::default(), storage)
        .await
        .unwrap();

    let refused = put_with(&store, alice, 21, FileMeta::default(), storage).await;
    assert_eq!(
        refused.unwrap_err(),
        DomainError::StorageExceeded {
            limit: StorageLimit::Total,
            remaining: 20
        }
    );
    assert_eq!(store.storage_used(alice).await, Ok(30));
    put_with(&store, alice, 20, FileMeta::default(), storage)
        .await
        .unwrap();
}

async fn concurrent_uploads_cannot_exceed_the_storage_limit<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let storage = StorageQuota {
        bytes_per_user: 50,
        file_bytes_per_day: 0,
    };
    let racers: Vec<_> = (0..4)
        .map(|_| {
            let store = store.clone();
            tokio::spawn(
                async move { put_with(&store, alice, 20, FileMeta::default(), storage).await },
            )
        })
        .collect();
    let mut stored = 0;
    for racer in racers {
        stored += usize::from(racer.await.unwrap().is_ok());
    }
    assert_eq!(stored, 2);
    assert_eq!(store.storage_used(alice).await, Ok(40));
}

async fn deleting_files_does_not_reset_the_daily_file_bytes<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let storage = StorageQuota {
        bytes_per_user: 0,
        file_bytes_per_day: 150,
    };
    // Images never count toward the file bytes.
    put_with(&store, alice, 90, FileMeta::default(), storage)
        .await
        .unwrap();
    let file = put_with(&store, alice, 100, report(ScanState::Clean), storage)
        .await
        .unwrap();
    store.delete(file.id).await.unwrap();

    let refused = put_with(&store, alice, 100, report(ScanState::Clean), storage).await;
    assert_eq!(
        refused.unwrap_err(),
        DomainError::StorageExceeded {
            limit: StorageLimit::FileDay,
            remaining: 50
        }
    );
    put_with(&store, alice, 50, report(ScanState::Clean), storage)
        .await
        .unwrap();
}

async fn a_file_upload_does_not_use_the_daily_image_bytes<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    put_with(&store, alice, 70, FileMeta::default(), unlimited())
        .await
        .unwrap();
    put_with(&store, alice, 90, report(ScanState::None), unlimited())
        .await
        .unwrap();

    let usage = store.quota_usage(alice, start()).await.unwrap();
    assert_eq!(usage.uploads_last_hour, 2, "files count as uploads");
    assert_eq!(usage.bytes_last_day, 70, "only images count as bytes");
    assert_eq!(
        usage.day_log.iter().map(|(_, bytes)| bytes).sum::<u64>(),
        70
    );
}

async fn an_upload_is_an_unscanned_image_unless_stored_as_a_file<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let image = put_sized(&store, alice, 3).await;
    let stored = report(ScanState::Pending);
    let file = put_with(&store, alice, 3, stored.clone(), unlimited())
        .await
        .unwrap();

    assert_eq!(
        store.file_meta(image.id).await,
        Ok(Some(FileMeta::default()))
    );
    assert_eq!(store.file_meta(file.id).await, Ok(Some(stored)));
    assert_eq!(store.file_meta(AttachmentId::new()).await, Ok(None));
}

async fn the_file_side_survives_a_claim<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let file = put_with(&store, alice, 3, report(ScanState::Pending), unlimited())
        .await
        .unwrap();
    claim(&store, &[file.id], alice).await;

    assert_eq!(
        store.file_meta(file.id).await,
        Ok(Some(report(ScanState::Pending)))
    );
}

async fn a_pending_file_takes_one_verdict<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let file = put_with(&store, alice, 3, report(ScanState::Pending), unlimited())
        .await
        .unwrap();
    let verdict = |from, to| store.set_scan_state(file.id, from, to, start());

    let stale = verdict(ScanState::Clean, ScanState::Quarantined).await;
    assert_eq!(stale, Ok(false));
    let first = verdict(ScanState::Pending, ScanState::Quarantined).await;
    assert_eq!(first, Ok(true));
    let release = verdict(ScanState::Quarantined, ScanState::Clean).await;
    assert_eq!(release, Ok(false));
    let again = verdict(ScanState::Pending, ScanState::Clean).await;
    assert_eq!(again, Ok(false));
    assert_eq!(
        store.file_meta(file.id).await,
        Ok(Some(report(ScanState::Quarantined)))
    );
}

async fn a_scan_state_only_moves_from_pending<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let image = put_sized(&store, alice, 3).await;

    let refused = store
        .set_scan_state(image.id, ScanState::None, ScanState::Pending, start())
        .await;
    assert_eq!(refused, Ok(false));
    let unknown = store
        .set_scan_state(
            AttachmentId::new(),
            ScanState::Pending,
            ScanState::Clean,
            start(),
        )
        .await;
    assert_eq!(unknown, Ok(false));
    assert_eq!(
        store.file_meta(image.id).await,
        Ok(Some(FileMeta::default()))
    );
    let deleted = put_with(&store, alice, 3, report(ScanState::Pending), unlimited())
        .await
        .unwrap();
    store.delete(deleted.id).await.unwrap();
    let late = store
        .set_scan_state(deleted.id, ScanState::Pending, ScanState::Clean, start())
        .await;
    assert_eq!(late, Ok(false));
    assert_eq!(store.file_meta(deleted.id).await, Ok(None));
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        storage_used_counts_the_live_bytes_of_one_user,
        storage_is_released_when_a_message_is_deleted,
        storage_is_released_when_the_user_is_deleted,
        storage_is_released_when_an_unclaimed_upload_is_collected,
        an_upload_over_the_storage_limit_is_refused_with_the_remaining_bytes,
        concurrent_uploads_cannot_exceed_the_storage_limit,
        deleting_files_does_not_reset_the_daily_file_bytes,
        a_file_upload_does_not_use_the_daily_image_bytes,
        an_upload_is_an_unscanned_image_unless_stored_as_a_file,
        the_file_side_survives_a_claim,
        a_pending_file_takes_one_verdict,
        a_scan_state_only_moves_from_pending,
    ]
}
