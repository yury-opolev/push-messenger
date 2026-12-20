//! An audit notice is a system entry: it never reaches the backend as a prompt, whoever
//! caused it.

use push_sdk::{Event, MessageKind};

use super::tests::{Harness, settle};

const NOTICE: &str = concat!(
    r#"{"v":1,"type":"audit_recording","actor":"00000000-0000-0000-0000-000000000000","#,
    r#""recorded":true,"retention_days":30,"reason":"member_audited"}"#
);

#[tokio::test(start_paused = true)]
async fn the_owners_audit_notice_starts_no_turn() {
    let h = Harness::started().await;
    let notice = h.messenger.message(
        h.messenger.conversation(),
        h.messenger.owner_id(),
        MessageKind::System,
        NOTICE,
    );
    h.messenger.inject(Event::MessageAdded(notice));
    settle().await;
    assert_eq!(h.count("prompt"), 0);
    assert!(h.messenger.texts().is_empty());
    let message = h.messenger.owner_says("hello");
    h.messenger.inject(Event::MessageAdded(message));
    settle().await;
    assert_eq!(h.count("prompt"), 1, "the owner's text still prompts");
}
