//! An audit notice is a system entry: it never reaches the backend as a prompt, whoever
//! caused it. The backend learns whether the owner's chat is recorded as a flag, apart
//! from the owner's text; a contact's text carries their chat's flag. The SDK's store is
//! the source of truth.

use push_bridge_control::AuditInfo;
use push_sdk::{
    AuditDisclosure, AuditReason, AuditSelf, ConnectionState, ContactState, ConversationId, Event,
    InboundPolicy, MessageKind, UserId,
};

use super::tests::{Harness, settle};
use crate::backend::{ContactInfo, TurnSource};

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

fn notice(recorded: bool) -> AuditDisclosure {
    AuditDisclosure {
        recorded,
        retention_days: 30,
        reason: AuditReason::MemberAudited,
        self_opted_out: true,
    }
}

const ON: AuditSelf = AuditSelf {
    enabled: true,
    opt_out_available: true,
    opted_out: false,
};

/// The backend's calls of the given kinds, in order.
fn calls(h: &Harness, prefixes: &[&str]) -> Vec<String> {
    let wanted = |call: &String| prefixes.iter().any(|prefix| call.starts_with(prefix));
    h.backend.calls().into_iter().filter(wanted).collect()
}

/// The owner says `text`, and the backend gets it as the `count`th call of `kind`.
async fn owner_says(h: &Harness, text: &str, kind: &str, count: usize) {
    h.messenger.owner_says(text);
    h.backend.wait_for(kind, count).await;
}

#[tokio::test(start_paused = true)]
async fn the_backend_gets_the_flag_apart_from_the_owner_s_text() {
    let h = Harness::started().await;
    h.messenger.change_audit_status(Some(ON));
    owner_says(&h, "one", "prompt", 1).await;
    h.messenger
        .change_audit(h.messenger.conversation(), notice(true));
    h.backend.turn_ended(false);
    owner_says(&h, "two", "prompt", 2).await;
    h.messenger
        .change_audit(h.messenger.conversation(), notice(false));
    h.backend.turn_ended(false);
    owner_says(&h, "three", "prompt", 3).await;
    assert_eq!(
        calls(&h, &["prompt", "recorded"]),
        [
            "prompt one",
            "recorded true",
            "prompt two",
            "recorded false",
            "prompt three"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_change_during_a_turn_reaches_the_backend_before_the_steer() {
    let h = Harness::started().await;
    h.messenger.change_audit_status(Some(ON));
    owner_says(&h, "one", "prompt", 1).await;
    h.backend.turn_started(TurnSource::Prompt);
    settle().await;
    h.messenger
        .change_audit(h.messenger.conversation(), notice(true));
    owner_says(&h, "two", "steer", 1).await;
    assert_eq!(
        calls(&h, &["prompt", "steer", "recorded"]),
        ["prompt one", "recorded true", "steer two"]
    );
}

#[tokio::test(start_paused = true)]
async fn audit_off_tells_the_backend_nothing() {
    let h = Harness::started().await;
    h.messenger
        .change_audit(ConversationId::new(), notice(true));
    owner_says(&h, "hi", "prompt", 1).await;
    h.messenger.change_audit_status(None);
    settle().await;
    assert_eq!(calls(&h, &["prompt", "recorded"]), ["prompt hi"]);
    assert!(!h.backend.calls()[0].contains("recorded"), "the start");
}

#[tokio::test(start_paused = true)]
async fn a_start_takes_the_stored_flag() {
    let h = Harness::started().await;
    h.messenger.change_audit_status(Some(ON));
    h.messenger
        .store_audit(h.messenger.conversation(), Some(notice(true)));
    owner_says(&h, "/new", "start", 2).await;
    let starts = calls(&h, &["start"]);
    assert!(starts[1].ends_with(" recorded=true"), "{starts:?}");
    h.messenger
        .store_audit(h.messenger.conversation(), Some(notice(false)));
    h.messenger
        .inject(Event::ConnectionStateChanged(ConnectionState::Offline));
    h.messenger
        .inject(Event::ConnectionStateChanged(ConnectionState::Connected));
    h.backend.wait_for("recorded false", 1).await;
}

#[tokio::test(start_paused = true)]
async fn the_store_wins_over_an_older_event_after_a_missed_transition() {
    let h = Harness::started().await;
    let owner = h.messenger.conversation();
    h.messenger.change_audit_status(Some(ON));
    h.messenger.change_audit(owner, notice(true));
    h.backend.wait_for("recorded true", 1).await;
    // The server stopped recording while the bridge was offline: the event was missed.
    h.messenger.store_audit(owner, Some(notice(false)));
    h.messenger
        .inject(Event::ConnectionStateChanged(ConnectionState::Offline));
    h.messenger
        .inject(Event::ConnectionStateChanged(ConnectionState::Connected));
    h.backend.wait_for("recorded false", 1).await;
    let expected = AuditInfo {
        enabled: true,
        opt_out_available: true,
        ..AuditInfo::default()
    };
    assert_eq!(h.control_status().audit, Some(expected));
}

#[tokio::test(start_paused = true)]
async fn a_conversation_snapshot_refreshes_the_flag_and_the_status() {
    let h = Harness::started().await;
    let owner = h.messenger.conversation();
    h.messenger.change_audit_status(Some(ON));
    h.messenger.store_audit(owner, Some(notice(true)));
    let snapshot = h.messenger.stored_conversation(owner);
    h.messenger.inject(Event::ConversationChanged(snapshot));
    h.backend.wait_for("recorded true", 1).await;
    assert_eq!(
        h.control_status().audit.map(|audit| audit.recorded),
        Some(true)
    );
    // Audit is turned off: the store drops the notice and the status.
    h.messenger.store_audit(owner, None);
    h.messenger.change_audit_status(None);
    h.backend.wait_for("recorded false", 1).await;
    assert_eq!(h.control_status().audit, None);
}

#[tokio::test(start_paused = true)]
async fn an_event_counts_only_until_the_conversation_is_stored_or_audit_is_off() {
    let h = Harness::started().await;
    h.messenger.change_audit_status(Some(ON));
    let owner = h.messenger.conversation();
    h.messenger.inject(Event::AuditChanged {
        conversation_id: owner,
        audit: notice(true),
    });
    h.backend.wait_for("recorded true", 1).await;
    h.messenger.change_audit_status(None);
    h.backend.wait_for("recorded false", 1).await;
}

#[tokio::test(start_paused = true)]
async fn the_status_shows_the_agent_s_own_audit_flags_only_while_audit_is_on() {
    let h = Harness::started().await;
    assert_eq!(h.control_status().audit, None, "audit off");
    h.messenger.change_audit_status(Some(ON));
    settle().await;
    let mut expected = AuditInfo {
        enabled: true,
        opt_out_available: true,
        ..AuditInfo::default()
    };
    assert_eq!(h.control_status().audit, Some(expected));
    h.messenger
        .change_audit(h.messenger.conversation(), notice(true));
    h.messenger
        .change_audit(ConversationId::new(), notice(false));
    settle().await;
    expected.recorded = true;
    expected.retention_days = 30;
    assert_eq!(h.control_status().audit, Some(expected));
}

#[tokio::test(start_paused = true)]
async fn a_contact_s_text_carries_their_chat_s_flag_only() {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.start();
    settle().await;
    h.messenger.change_audit_status(Some(ON));
    let [alice, bob] = ["alice", "bob"].map(|handle| {
        let user = h.messenger.add_user(handle, false);
        h.messenger.set_contact(user, ContactState::Accepted);
        user
    });
    h.messenger
        .change_audit(h.messenger.conversation_with(alice), notice(true));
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
    assert!(calls(&h, &["recorded"]).is_empty(), "not the owner's chat");
}

#[tokio::test(start_paused = true)]
async fn echo_s_ask_works_in_a_recorded_chat() {
    let mut h = Harness::echo(300);
    h.messenger.change_audit_status(Some(ON));
    h.messenger
        .store_audit(h.messenger.conversation(), Some(notice(true)));
    h.start();
    settle().await;
    h.messenger.owner_says("ask");
    h.card(1).await;
}

#[tokio::test(start_paused = true)]
async fn audit_off_overrides_a_stored_notice_before_the_listing() {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.start();
    settle().await;
    let alice = h.messenger.add_user("alice", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    h.messenger.change_audit_status(Some(ON));
    for conversation in [
        h.messenger.conversation(),
        h.messenger.conversation_with(alice),
    ] {
        h.messenger.change_audit(conversation, notice(true));
    }
    h.backend.wait_for("recorded true", 1).await;
    // A reconnect's Ready says audit is off; the stored notices stay until a listing.
    h.messenger.change_audit_status(None);
    h.backend.wait_for("recorded false", 1).await;
    owner_says(&h, "hi", "prompt", 1).await;
    h.messenger.says(alice, "hello");
    h.backend.wait_for("contact", 1).await;
    assert_eq!(
        calls(&h, &["prompt", "recorded"]),
        ["recorded true", "recorded false", "prompt hi"]
    );
    assert!(!h.backend.contact_infos()[0].recorded);
    assert_eq!(h.control_status().audit, None);
}
