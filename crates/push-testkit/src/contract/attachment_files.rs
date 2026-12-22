//! File attachments: the file side of an attachment row and the bytes a user stores.

use chrono::{DateTime, TimeDelta, Utc};
use push_domain::{
    Attachment, AttachmentFileStore, AttachmentId, AttachmentKind, AttachmentStore, FileMeta,
    ScanState, Store, Tx, UserId,
};

use super::attachments::{claim, publish, roomy, upload};
use super::{add_users, start};
use crate::{Backend, Case, case_list};

/// Stores an unclaimed upload of `size` bytes.
async fn put_sized<S: Store>(
    store: &S,
    uploader: UserId,
    size: u64,
    at: DateTime<Utc>,
) -> Attachment {
    let attachment = Attachment {
        size,
        ..upload(uploader, at)
    };
    publish(store, attachment.clone(), &roomy(), size, at)
        .await
        .unwrap();
    attachment
}

fn report() -> FileMeta {
    FileMeta {
        kind: AttachmentKind::File,
        file_name: "report.pdf".into(),
        scan_state: ScanState::Pending,
        upload_sha256: Some(vec![9; 32]),
    }
}

async fn storage_used_counts_the_live_bytes_of_one_user<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let (alice, bob) = (UserId::new(), UserId::new());
    add_users(&store, &[alice, bob]).await;
    assert_eq!(store.storage_used(alice).await, Ok(0));
    put_sized(&store, alice, 10, start()).await;
    let claimed = put_sized(&store, alice, 20, start()).await;
    claim(&store, &[claimed.id], alice).await;
    put_sized(&store, bob, 5, start()).await;

    assert_eq!(store.storage_used(alice).await, Ok(30));
    assert_eq!(store.storage_used(bob).await, Ok(5));
    assert_eq!(store.storage_used(UserId::new()).await, Ok(0));
}

async fn storage_is_released_when_a_message_is_deleted<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let sent = put_sized(&store, alice, 10, start()).await;
    let kept = put_sized(&store, alice, 4, start()).await;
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
    put_sized(&store, alice, 10, start()).await;
    let claimed = put_sized(&store, alice, 4, start()).await;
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
    put_sized(&store, alice, 10, start()).await;
    let later = start() + TimeDelta::hours(23);
    put_sized(&store, alice, 6, later).await;
    assert_eq!(store.storage_used(alice).await, Ok(16));

    store
        .collect_garbage(start() + TimeDelta::hours(25))
        .await
        .unwrap();
    assert_eq!(store.storage_used(alice).await, Ok(6));
}

async fn an_upload_is_an_unscanned_image_until_its_file_side_is_set<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let attachment = put_sized(&store, alice, 3, start()).await;

    assert_eq!(
        store.file_meta(attachment.id).await,
        Ok(Some(FileMeta::default()))
    );
    assert_eq!(store.file_meta(AttachmentId::new()).await, Ok(None));
}

async fn the_file_side_survives_a_claim_and_a_scan_verdict<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let attachment = put_sized(&store, alice, 3, start()).await;
    assert_eq!(store.set_file_meta(attachment.id, report()).await, Ok(true));
    claim(&store, &[attachment.id], alice).await;
    assert_eq!(store.file_meta(attachment.id).await, Ok(Some(report())));

    let verdict = store
        .set_scan_state(attachment.id, ScanState::Quarantined)
        .await;
    assert_eq!(verdict, Ok(true));
    let expected = FileMeta {
        scan_state: ScanState::Quarantined,
        ..report()
    };
    assert_eq!(store.file_meta(attachment.id).await, Ok(Some(expected)));
}

async fn the_file_side_of_a_missing_attachment_is_not_written<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let attachment = put_sized(&store, alice, 3, start()).await;
    store.delete(attachment.id).await.unwrap();

    assert_eq!(
        store.set_file_meta(attachment.id, report()).await,
        Ok(false)
    );
    assert_eq!(
        store.set_scan_state(attachment.id, ScanState::Clean).await,
        Ok(false)
    );
    assert_eq!(store.file_meta(attachment.id).await, Ok(None));
}

pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        storage_used_counts_the_live_bytes_of_one_user,
        storage_is_released_when_a_message_is_deleted,
        storage_is_released_when_the_user_is_deleted,
        storage_is_released_when_an_unclaimed_upload_is_collected,
        an_upload_is_an_unscanned_image_until_its_file_side_is_set,
        the_file_side_survives_a_claim_and_a_scan_verdict,
        the_file_side_of_a_missing_attachment_is_not_written,
    ]
}
