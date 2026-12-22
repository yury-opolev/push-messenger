//! Content scans: the files that wait for a verdict are leased to one worker at a time, and
//! the bytes of quarantined files are released once their retention is over.

use chrono::TimeDelta;
use push_domain::attachments::BlobRecord;
use push_domain::{
    Attachment, AttachmentFileStore, AttachmentId, AttachmentStore, FileMeta, FileUpload,
    ScanState, ScanTx, StorageQuota, Store, Tx, UserId,
};

use super::attachment_files::{put_with, report};
use super::attachments::{claim, roomy, upload};
use super::{add_users, start};
use crate::{Backend, Case, case_list};

const LEASE: TimeDelta = TimeDelta::seconds(60);

async fn pending<S: Store>(store: &S, uploader: UserId) -> Attachment {
    let meta = report(ScanState::Pending);
    put_with(store, uploader, 3, meta, Default::default())
        .await
        .unwrap()
}

fn ids(claimed: Vec<Attachment>) -> Vec<AttachmentId> {
    claimed
        .into_iter()
        .map(|attachment| attachment.id)
        .collect()
}

async fn a_claim_leases_only_pending_files_and_only_once<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let waiting = pending(&store, alice).await;
    for meta in [report(ScanState::Clean), FileMeta::default()] {
        put_with(&store, alice, 3, meta, Default::default())
            .await
            .unwrap();
    }
    let now = start();

    assert_eq!(
        ids(store.claim_pending_scans(now, LEASE, 10).await.unwrap()),
        vec![waiting.id]
    );
    assert!(
        store
            .claim_pending_scans(now, LEASE, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let later = now + LEASE;
    assert_eq!(
        ids(store.claim_pending_scans(later, LEASE, 10).await.unwrap()),
        vec![waiting.id],
        "a lease that ran out is taken again"
    );
}

async fn a_claim_takes_the_limit_and_leaves_the_rest<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let (first, second) = (pending(&store, alice).await, pending(&store, alice).await);

    let one = store.claim_pending_scans(start(), LEASE, 1).await.unwrap();
    let rest = store.claim_pending_scans(start(), LEASE, 5).await.unwrap();
    let mut taken = ids(one);
    taken.extend(ids(rest));
    taken.sort();
    let mut expected = vec![first.id, second.id];
    expected.sort();
    assert_eq!(taken, expected);
}

async fn a_verdict_ends_the_scan_claim<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let file = pending(&store, alice).await;
    let verdict = store
        .set_scan_state(file.id, ScanState::Pending, ScanState::Clean, start())
        .await;
    assert_eq!(verdict, Ok(true));

    let claimed = store.claim_pending_scans(start() + LEASE, LEASE, 10).await;
    assert_eq!(claimed, Ok(Vec::new()));
}

async fn quarantined_bytes_are_released_once_their_retention_is_over<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let bad = pending(&store, alice).await;
    let good = pending(&store, alice).await;
    let at = start();
    let set = |id, to| store.set_scan_state(id, ScanState::Pending, to, at);
    assert_eq!(set(bad.id, ScanState::Quarantined).await, Ok(true));
    assert_eq!(set(good.id, ScanState::Clean).await, Ok(true));

    let early = at - TimeDelta::seconds(1);
    assert_eq!(store.release_quarantined(early, 10).await, Ok(Vec::new()));
    assert_eq!(store.storage_used(alice).await, Ok(6));
    assert_eq!(store.release_quarantined(at, 10).await, Ok(vec![bad.id]));
    assert_eq!(
        store.storage_used(alice).await,
        Ok(3),
        "released bytes are no longer counted"
    );
    assert_eq!(store.release_quarantined(at, 10).await, Ok(Vec::new()));
    let kept = store.scan_attachments(None, 10).await.unwrap();
    assert_eq!(ids(kept), vec![good.id], "released bytes are not listed");
    let state = store.file_meta(bad.id).await.unwrap().unwrap().scan_state;
    assert_eq!(state, ScanState::Quarantined);
}

async fn released_object_store_bytes_wait_in_the_deletion_queue<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let attachment = Attachment {
        size: 3,
        ..upload(alice, start())
    };
    store.reserve_blob(attachment.id).await.unwrap();
    let blob = BlobRecord {
        backend: "object-store".into(),
        object_id: attachment.id,
        envelope: Some("wrapped".into()),
    };
    let stored = FileUpload {
        attachment: attachment.clone(),
        blob,
        meta: report(ScanState::Pending),
        storage: StorageQuota::default(),
        max_file_bytes: 100,
        session: None,
    };
    store.put_file(stored, &roomy(), 3, start()).await.unwrap();
    let quarantine = ScanState::Quarantined;
    let set = store.set_scan_state(attachment.id, ScanState::Pending, quarantine, start());
    assert_eq!(set.await, Ok(true));
    assert_eq!(
        store
            .claim_blob_deletions(start(), 10)
            .await
            .map(|due| due.len()),
        Ok(0)
    );

    let released = store.release_quarantined(start(), 10).await;
    assert_eq!(released, Ok(vec![attachment.id]));

    // PostgreSQL stamps the queue with its own clock, so ask from well after it.
    let later = chrono::Utc::now() + TimeDelta::hours(1);
    let due = store.claim_blob_deletions(later, 10).await.unwrap();
    let queued: Vec<_> = due
        .iter()
        .map(|d| (d.object_id, d.backend.as_str()))
        .collect();
    assert_eq!(queued, vec![(attachment.id, "object-store")]);
}
async fn a_verdict_in_a_transaction_commits_or_rolls_back_with_it<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let file = pending(&store, alice).await;
    let state = || async { store.file_meta(file.id).await.unwrap().unwrap().scan_state };

    let mut tx = store.begin().await.unwrap();
    let moved = tx
        .set_scan_state(file.id, ScanState::Pending, ScanState::Quarantined, start())
        .await;
    assert_eq!(moved.map(|found| found.is_some()), Ok(true));
    tx.rollback().await.unwrap();
    assert_eq!(
        state().await,
        ScanState::Pending,
        "a rolled back verdict is no verdict"
    );

    let mut tx = store.begin().await.unwrap();
    let first = tx.set_scan_state(file.id, ScanState::Pending, ScanState::Clean, start());
    assert_eq!(first.await.map(|found| found.is_some()), Ok(true));
    let second = tx.set_scan_state(file.id, ScanState::Pending, ScanState::Quarantined, start());
    assert_eq!(second.await, Ok(None));
    tx.commit().await.unwrap();
    assert_eq!(state().await, ScanState::Clean);
}
async fn a_verdict_returns_the_row_as_it_is_when_it_commits<B: Backend>(backend: &B) {
    let store = backend.store().await;
    let alice = UserId::new();
    add_users(&store, &[alice]).await;
    let file = pending(&store, alice).await;
    assert_eq!(file.message, None);
    // A send claims the file after it was read and before the verdict commits.
    let (conversation, message, _) = claim(&store, &[file.id], alice).await;

    let mut tx = store.begin().await.unwrap();
    let found = tx
        .set_scan_state(file.id, ScanState::Pending, ScanState::Clean, start())
        .await;
    tx.commit().await.unwrap();

    let found = found.unwrap().expect("the verdict moved the file");
    assert_eq!(
        (found.conversation, found.message),
        (Some(conversation), Some(message))
    );
    assert_eq!(found.file.scan_state, ScanState::Clean);
    let gone = store
        .begin()
        .await
        .unwrap()
        .set_scan_state(
            AttachmentId::new(),
            ScanState::Pending,
            ScanState::Clean,
            start(),
        )
        .await;
    assert_eq!(gone, Ok(None));
}
pub(super) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_claim_leases_only_pending_files_and_only_once,
        a_claim_takes_the_limit_and_leaves_the_rest,
        a_verdict_ends_the_scan_claim,
        a_verdict_in_a_transaction_commits_or_rolls_back_with_it,
        a_verdict_returns_the_row_as_it_is_when_it_commits,
        quarantined_bytes_are_released_once_their_retention_is_over,
        released_object_store_bytes_wait_in_the_deletion_queue,
    ]
}
