//! What the owner is told when `bypassPermissions` is the default.

use push_sdk::{ContactState, InboundPolicy, UserId};

use super::default_bypass_tests::{told, yolo};
use super::ending_tests::asked_for_bypass;
use super::{BYPASS, owner_says, reaches, said};
use crate::backend::{PermissionMode, Restored, Started};
use crate::core::BridgeOptions;
use crate::core::own_agents::tests::add_own_agent;
use crate::core::tests::{Harness, settle};

const WARNING: &str = "may hold texts of other people";

fn warnings(h: &Harness) -> usize {
    let replies = h.replies();
    replies.iter().filter(|text| text.contains(WARNING)).count()
}

/// @alice, whom the policy lets in from now on.
async fn open_to_alice(h: &Harness) -> UserId {
    let alice = h.messenger.add_user("alice", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    h.messenger.change_inbound(InboundPolicy::Contacts);
    settle().await;
    alice
}

/// A bridge in yolo that starts with the stored session `s-9`.
async fn resumed(is_noted: bool) -> Harness {
    let mut h = Harness::named("Test");
    h.options = BridgeOptions {
        default_mode: PermissionMode::BypassPermissions,
        own_agents_in_bypass: true,
        ..BridgeOptions::default()
    };
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::OwnerAgents);
    let folder = crate::core::folder_key(&h.work);
    let store = |state: &mut crate::state::State| {
        state.sessions.insert(folder, "s-9".into());
        if is_noted {
            state.outsider_sessions.insert("s-9".into());
        }
    };
    h.state.update(store).unwrap();
    h.start();
    h.backend.wait_for("start", 1).await;
    settle().await;
    h
}

#[tokio::test(start_paused = true)]
async fn a_start_in_bypass_warns_when_others_may_have_written_in_the_session() {
    let h = resumed(true).await;
    assert_eq!(warnings(&h), 1, "{:?}", h.replies());
    assert!(said(&h, "Send /new to leave them out."));
    owner_says(&h, "/new").await;
    assert_eq!(warnings(&h), 1, "the new session holds none");
    owner_says(&h, "/resume s-9").await;
    assert_eq!(warnings(&h), 1, "it was said of this session");

    assert_eq!(warnings(&resumed(false).await), 0);
}

#[tokio::test(start_paused = true)]
async fn yolo_without_a_card_warns_of_what_others_wrote_since() {
    let h = resumed(true).await;
    let alice = open_to_alice(&h).await;
    owner_says(&h, "/mode default").await;
    assert!(reaches(&h, alice, "one").await);
    owner_says(&h, "/yolo").await;
    assert!(h.cards().is_empty());
    assert_eq!(warnings(&h), 2, "{:?}", h.replies());
}

#[tokio::test(start_paused = true)]
async fn yolo_is_refused_while_a_contact_s_text_is_at_work_also_without_a_card() {
    let (h, _) = yolo(false).await;
    let alice = open_to_alice(&h).await;
    owner_says(&h, "/mode default").await;
    let end = h.backend.hold_next_contact_turn();
    assert!(reaches(&h, alice, "one").await);
    owner_says(&h, "/yolo").await;
    assert!(said(&h, "Approvals stay on: "), "{:?}", h.replies());
    assert_eq!(h.count(BYPASS), 0);
    drop(end);
}

#[tokio::test(start_paused = true)]
async fn after_an_upgrade_the_default_comes_back_without_a_card() {
    let (h, _) = yolo(false).await;
    h.backend.next_start(Ok(Started {
        session_id: "session-1".into(),
        engine_instance: Some("new".into()),
        version: None,
        restored: Some(Restored::default()),
    }));
    let program = h.program("build one");
    h.pause(None).await.unwrap().unwrap();
    std::fs::write(&program, "build number two").unwrap();
    h.backend.wait_for("start", 2).await;
    h.backend.wait_for(BYPASS, 1).await;
    settle().await;
    assert!(h.cards().is_empty());
    assert!(!said(&h, "confirm to turn them off again"));
    assert!(said(&h, "Approvals are off."), "{:?}", h.replies());
}

#[tokio::test(start_paused = true)]
async fn a_new_session_says_that_approvals_are_off() {
    let (h, _) = yolo(false).await;
    owner_says(&h, "/mode default").await;
    owner_says(&h, "/new").await;
    h.reply_containing("have ended. Approvals are off.").await;
}

#[tokio::test(start_paused = true)]
async fn status_says_when_the_other_setting_keeps_own_agents_out() {
    let (h, helper) = yolo(true).await;
    let is_out = "\"Who can message it\" in the app is \"Only me\"";
    owner_says(&h, "/status").await;
    assert!(said(&h, "held back, except your own agents"));
    assert!(!said(&h, is_out));

    h.messenger.change_inbound(InboundPolicy::OwnerOnly);
    settle().await;
    assert!(!reaches(&h, helper, "one").await);
    let before = h.replies().len();
    owner_says(&h, "/status").await;
    let text = h.replies()[before..].concat();
    assert!(text.contains(is_out), "{text}");
    assert!(!text.contains("except"), "{text}");
}

#[tokio::test(start_paused = true)]
async fn the_card_names_the_own_agents_that_are_let_in() {
    let (h, _) = super::default_bypass_tests::started(PermissionMode::Default, true).await;
    let card = asked_for_bypass(&h).await;
    assert!(card.contains("except texts of your own agents"), "{card}");
}

#[tokio::test(start_paused = true)]
async fn own_agents_stay_out_while_the_mode_changes() {
    let (h, helper) = yolo(true).await;
    owner_says(&h, "/mode default").await;
    let release = h.backend.hold_next_command();
    owner_says(&h, "/yolo").await;
    assert!(!reaches(&h, helper, "one").await);
    drop(release);
    settle().await;
    assert!(reaches(&h, helper, "two").await);
}

#[tokio::test(start_paused = true)]
async fn an_agent_of_somebody_else_is_no_own_agent() {
    let (h, _) = yolo(true).await;
    let alice = open_to_alice(&h).await;
    let stranger = h.messenger.add_agent("stranger", alice);
    h.messenger.set_contact(stranger, ContactState::Accepted);
    let helper = add_own_agent(&h.messenger, "second");
    assert!(!reaches(&h, stranger, "one").await);
    assert!(reaches(&h, helper, "two").await);
    assert_eq!(told(&h, stranger), 0);
}
