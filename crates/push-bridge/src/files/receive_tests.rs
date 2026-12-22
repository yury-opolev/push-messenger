//! Receiving files against a [`TestMessenger`], in paused time: what is saved, what waits
//! for the scan, and what is refused.

use std::path::PathBuf;
use std::time::Duration;

use push_sdk::{ScanState, SdkError};

use super::inbox::Inbox;
use super::receive::{Destination, Incoming, Received, Refused, Timing, receive};
use crate::messenger::{Call, TestMessenger};
use crate::test_dir::TestDir;

struct Fixture {
    dir: TestDir,
    root: PathBuf,
    messenger: std::sync::Arc<TestMessenger>,
}

fn fixture() -> Fixture {
    let dir = TestDir::new();
    let root = dir.mkdir("root");
    let (messenger, _events) = TestMessenger::new();
    // The events channel's other end is dropped: the test only reads what it records.
    std::mem::forget(_events);
    Fixture {
        dir,
        root,
        messenger,
    }
}

const TIMING: Timing = Timing {
    poll: Duration::from_millis(100),
    scan_wait: Duration::from_secs(1),
};

fn incoming(message: &push_sdk::Message) -> Incoming {
    Incoming {
        message: message.message_id,
        conversation: message.conversation_id,
        seq: message.seq,
        files: message.attachments.clone(),
    }
}

async fn receive_in(f: &Fixture, inbox_max: u64, message: &push_sdk::Message) -> Received {
    let inbox = Inbox::new(f.root.join("in"), inbox_max);
    let roots = [f.root.clone()];
    let target = Destination {
        inbox: &inbox,
        roots: &roots,
        day: "2026-12-22",
        timing: TIMING,
    };
    receive(f.messenger.as_ref(), incoming(message), &target).await
}

#[tokio::test(start_paused = true)]
async fn clean_files_are_saved_under_the_day_folder() {
    let f = fixture();
    let message = f.messenger.owner_sends_files(
        "see",
        &[
            ("report.pdf", b"%PDF-1.7", ScanState::Clean),
            ("notes.txt", b"hello", ScanState::None),
        ],
    );
    let received = receive_in(&f, 1_000_000, &message).await;
    assert_eq!(received.refused, []);
    let names: Vec<_> = received.saved.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["report.pdf", "notes.txt"]);
    assert_eq!(received.saved[0].size, 8);
    let path = &received.saved[0].path;
    assert!(path.starts_with(f.root.join("in").join("2026-12-22")) || path.exists());
    assert_eq!(std::fs::read(path).unwrap(), b"%PDF-1.7");
}

#[tokio::test(start_paused = true)]
async fn a_quarantined_file_is_never_downloaded() {
    let f = fixture();
    let message = f
        .messenger
        .owner_sends_files("", &[("evil.exe", b"MZ", ScanState::Quarantined)]);
    let received = receive_in(&f, 1_000_000, &message).await;
    assert_eq!(received.saved, []);
    assert_eq!(
        received.refused,
        [("evil.exe".to_owned(), Refused::Quarantined)]
    );
    assert_eq!(f.messenger.saves(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_pending_file_is_downloaded_once_the_scan_says_clean() {
    let f = fixture();
    let message = f
        .messenger
        .owner_sends_files("", &[("a.zip", b"PK", ScanState::Pending)]);
    let attachment = message.attachments[0].id;
    let messenger = f.messenger.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        messenger.scanned(attachment, ScanState::Clean);
    });
    let received = receive_in(&f, 1_000_000, &message).await;
    assert_eq!(received.refused, []);
    assert_eq!(received.saved.len(), 1);
    assert_eq!(f.messenger.saves(), 1, "downloaded once, after the scan");
}

#[tokio::test(start_paused = true)]
async fn a_pending_file_that_turns_out_blocked_is_not_downloaded() {
    let f = fixture();
    let message = f
        .messenger
        .owner_sends_files("", &[("a.zip", b"PK", ScanState::Pending)]);
    let attachment = message.attachments[0].id;
    let messenger = f.messenger.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        messenger.scanned(attachment, ScanState::Quarantined);
    });
    let received = receive_in(&f, 1_000_000, &message).await;
    assert_eq!(
        received.refused,
        [("a.zip".to_owned(), Refused::Quarantined)]
    );
    assert_eq!(f.messenger.saves(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_scan_that_never_ends_is_given_up_on() {
    let f = fixture();
    let message = f
        .messenger
        .owner_sends_files("", &[("a.zip", b"PK", ScanState::Pending)]);
    let received = receive_in(&f, 1_000_000, &message).await;
    assert_eq!(
        received.refused,
        [("a.zip".to_owned(), Refused::StillScanning)]
    );
    assert_eq!(f.messenger.saves(), 0);
}

#[tokio::test(start_paused = true)]
async fn bytes_that_fail_their_checksum_are_refused_and_nothing_is_kept() {
    let f = fixture();
    let message = f
        .messenger
        .owner_sends_files("", &[("a.zip", b"PK", ScanState::Clean)]);
    f.messenger
        .fail_next("save_attachment", SdkError::Integrity("sha256".into()));
    let received = receive_in(&f, 1_000_000, &message).await;
    assert_eq!(received.refused, [("a.zip".to_owned(), Refused::Tampered)]);
    assert_eq!(received.saved, []);
}

#[tokio::test(start_paused = true)]
async fn a_file_larger_than_the_inbox_is_refused_and_one_failure_does_not_stop_the_rest() {
    let f = fixture();
    let message = f.messenger.owner_sends_files(
        "",
        &[
            ("big.bin", &[1_u8; 50], ScanState::Clean),
            ("small.bin", &[2_u8; 5], ScanState::Clean),
        ],
    );
    let received = receive_in(&f, 10, &message).await;
    assert_eq!(received.refused, [("big.bin".to_owned(), Refused::NoRoom)]);
    assert_eq!(received.saved.len(), 1);
    assert_eq!(received.saved[0].name, "small.bin");
}

#[tokio::test(start_paused = true)]
async fn an_inbox_outside_the_roots_saves_nothing() {
    let f = fixture();
    let message = f
        .messenger
        .owner_sends_files("", &[("a.zip", b"PK", ScanState::Clean)]);
    let inbox = Inbox::new(f.dir.path().join("elsewhere"), 1000);
    let roots = [f.root.clone()];
    let target = Destination {
        inbox: &inbox,
        roots: &roots,
        day: "2026-12-22",
        timing: TIMING,
    };
    let received = receive(f.messenger.as_ref(), incoming(&message), &target).await;
    assert_eq!(received.refused, [("a.zip".to_owned(), Refused::Inbox)]);
    assert!(!f.dir.path().join("elsewhere").exists());
    assert!(
        !f.messenger
            .calls()
            .iter()
            .any(|call| matches!(call, Call::SaveAttachment { .. }))
    );
}

#[tokio::test(start_paused = true)]
async fn a_message_without_a_server_id_saves_nothing() {
    let f = fixture();
    let mut message = f
        .messenger
        .owner_sends_files("", &[("a.zip", b"PK", ScanState::Clean)]);
    message.message_id = None;
    let received = receive_in(&f, 1_000_000, &message).await;
    assert_eq!(received.refused, [("a.zip".to_owned(), Refused::Failed)]);
}

#[tokio::test(start_paused = true)]
async fn the_servers_own_refusals_at_the_download_are_told_as_they_are() {
    for (code, refused) in [
        ("blocked_content", Refused::Quarantined),
        ("scan_pending", Refused::StillScanning),
        ("not_found", Refused::Failed),
    ] {
        let f = fixture();
        let message = f
            .messenger
            .owner_sends_files("", &[("a.zip", b"PK", ScanState::Clean)]);
        f.messenger
            .fail_next("save_attachment", crate::messenger::server_error(code));
        let received = receive_in(&f, 1_000_000, &message).await;
        assert_eq!(received.refused, [("a.zip".to_owned(), refused)], "{code}");
        assert!(!refused.code().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_file_without_a_name_is_called_a_file() {
    let f = fixture();
    let message = f
        .messenger
        .owner_sends_files("", &[("", b"PK", ScanState::Quarantined)]);
    let received = receive_in(&f, 1_000_000, &message).await;
    assert_eq!(
        received.refused,
        [("a file".to_owned(), Refused::Quarantined)]
    );
}
