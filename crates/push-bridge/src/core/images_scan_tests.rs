//! The owner's images while the server scans them (`PUSH_ATTACHMENT_SCAN_IMAGES`): a pending
//! image is waited for, a blocked one is skipped with a note, in paused time.

use std::time::Duration;

use push_sdk::ScanState;

use super::images_tests::last_prompt;
use super::tests::{Harness, settle};
use crate::images::tests::png;
use crate::messenger::Call;

fn downloads(h: &Harness) -> usize {
    let calls = h.messenger.calls();
    let downloads = calls
        .iter()
        .filter(|call| matches!(call, Call::DownloadAttachment { .. }));
    downloads.count()
}

#[tokio::test(start_paused = true)]
async fn a_pending_image_is_waited_for_and_then_reaches_the_backend() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.messenger.next_images_scan(ScanState::Pending);
    let message = h
        .messenger
        .owner_sends_images("look", &[("image/png", png())]);
    settle().await;
    assert_eq!(
        downloads(&h),
        0,
        "nothing is downloaded while it is pending"
    );

    h.messenger
        .scanned(message.attachments[0].id, ScanState::Clean);
    tokio::time::sleep(Duration::from_secs(5)).await;
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(last_prompt(&h), "prompt look [image/png 21 B]");
    assert_eq!(h.backend.images().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_blocked_image_is_skipped_with_a_note_and_never_downloaded() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.messenger.next_images_scan(ScanState::Quarantined);
    h.messenger
        .owner_sends_images("look", &[("image/png", png())]);
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(
        last_prompt(&h),
        "prompt look\n(1 image blocked by the content scan)"
    );
    assert!(h.backend.images().is_empty());
    assert_eq!(downloads(&h), 0);
}

#[tokio::test(start_paused = true)]
async fn an_image_still_pending_after_the_scan_wait_is_noted() {
    let h = Harness::started().await;
    h.backend.set_accepts_images(true);
    h.messenger.next_images_scan(ScanState::Pending);
    h.messenger
        .owner_sends_images("look", &[("image/png", png())]);
    tokio::time::sleep(Duration::from_secs(125)).await;
    h.backend.wait_for("prompt", 1).await;
    assert_eq!(
        last_prompt(&h),
        "prompt look\n(1 image could not be loaded)"
    );
    assert!(h.backend.images().is_empty());
}
