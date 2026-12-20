//! An audit notice is a system entry: it never reaches the backend as a prompt, whoever
//! caused it.

use push_sdk::{ConversationId, Event, MessageKind, UserId};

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

#[tokio::test(start_paused = true)]
async fn a_notice_as_text_from_no_member_gets_no_prompt_and_no_reply() {
    let h = Harness::started().await;
    let nobody = UserId(uuid::Uuid::nil());
    let notice = "This conversation is recorded for audit. Retention: 30 days.";
    settle().await;
    let before = h.messenger.calls();
    for conversation in [h.messenger.conversation(), ConversationId::new()] {
        let text = h
            .messenger
            .message(conversation, nobody, MessageKind::Text, notice);
        h.messenger.inject(Event::MessageAdded(text));
    }
    settle().await;
    assert_eq!(h.count("prompt"), 0);
    assert_eq!(h.messenger.calls(), before, "nothing is sent back");
}
