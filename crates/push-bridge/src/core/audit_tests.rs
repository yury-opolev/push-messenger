//! An audit notice is a system entry: it never reaches the backend as a prompt, whoever
//! caused it. While a conversation is recorded, its texts reach the backend with the
//! recorded line; with audit off, they reach it unchanged.

use push_bridge_control::AuditInfo;
use push_sdk::{
    AuditDisclosure, AuditReason, AuditSelf, ContactState, ConversationId, Event, InboundPolicy,
    MessageKind, UserId,
};

use super::tests::{Harness, settle};
use crate::backend::ContactInfo;
use crate::recorded::RECORDED_LINE;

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

/// The conversation's audit state changes to `recorded`.
fn audit_changed(h: &Harness, conversation: ConversationId, recorded: bool) {
    let audit = AuditDisclosure {
        recorded,
        retention_days: 30,
        reason: AuditReason::MemberAudited,
        self_opted_out: true,
    };
    h.messenger.inject(Event::AuditChanged {
        conversation_id: conversation,
        audit,
    });
}

#[tokio::test(start_paused = true)]
async fn a_recorded_owner_prompt_has_the_line_and_audit_off_changes_nothing() {
    let h = Harness::started().await;
    h.messenger
        .inject(Event::MessageAdded(h.messenger.owner_says("one")));
    h.backend.wait_for("prompt", 1).await;
    audit_changed(&h, h.messenger.conversation(), true);
    h.backend.turn_ended(false);
    h.messenger
        .inject(Event::MessageAdded(h.messenger.owner_says("two")));
    h.backend.wait_for("prompt", 2).await;
    audit_changed(&h, h.messenger.conversation(), false);
    h.backend.turn_ended(false);
    h.messenger
        .inject(Event::MessageAdded(h.messenger.owner_says("three")));
    h.backend.wait_for("prompt", 3).await;
    let prompts: Vec<String> = h
        .backend
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("prompt"))
        .collect();
    assert_eq!(
        prompts,
        [
            "prompt one".to_owned(),
            format!("prompt {RECORDED_LINE}\ntwo"),
            "prompt three".to_owned(),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn another_recorded_conversation_leaves_the_owner_s_prompt_alone() {
    let h = Harness::started().await;
    audit_changed(&h, ConversationId::new(), true);
    h.messenger
        .inject(Event::MessageAdded(h.messenger.owner_says("hi")));
    h.backend.wait_for("prompt", 1).await;
    assert!(h.backend.calls().contains(&"prompt hi".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn a_start_after_the_change_is_recorded() {
    let h = Harness::started().await;
    assert!(!h.backend.calls()[0].contains("recorded"), "audit off");
    audit_changed(&h, h.messenger.conversation(), true);
    h.messenger
        .inject(Event::MessageAdded(h.messenger.owner_says("/new")));
    h.backend.wait_for("start", 2).await;
    let starts: Vec<String> = h
        .backend
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("start"))
        .collect();
    assert!(starts[1].ends_with(" recorded=true"), "{starts:?}");
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_text_carries_their_chat_s_flag_only() {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.start();
    settle().await;
    let [alice, bob] = ["alice", "bob"].map(|handle| {
        let user = h.messenger.add_user(handle, false);
        h.messenger.set_contact(user, ContactState::Accepted);
        user
    });
    audit_changed(&h, h.messenger.conversation_with(alice), true);
    h.messenger.says(alice, "hi");
    h.backend.wait_for("contact", 1).await;
    h.messenger.says(bob, "hello");
    h.backend.wait_for("contact", 2).await;
    let recorded: Vec<bool> = h
        .backend
        .contact_infos()
        .iter()
        .map(|info: &ContactInfo| info.recorded)
        .collect();
    assert_eq!(recorded, [true, false]);
}

#[tokio::test(start_paused = true)]
async fn the_status_shows_the_agent_s_own_audit_flags_only_while_audit_is_on() {
    let h = Harness::started().await;
    assert_eq!(h.control_status().audit, None, "audit off");
    let own = AuditSelf {
        enabled: true,
        opt_out_available: true,
        opted_out: false,
    };
    h.messenger.inject(Event::AuditStatusChanged(Some(own)));
    settle().await;
    let mut expected = AuditInfo {
        enabled: true,
        opt_out_available: true,
        ..AuditInfo::default()
    };
    assert_eq!(h.control_status().audit, Some(expected));
    audit_changed(&h, h.messenger.conversation(), true);
    audit_changed(&h, ConversationId::new(), false);
    settle().await;
    expected.recorded = true;
    expected.retention_days = 30;
    assert_eq!(h.control_status().audit, Some(expected));
    h.messenger.inject(Event::AuditStatusChanged(None));
    settle().await;
    assert_eq!(h.control_status().audit, None, "audit turned off");
}
