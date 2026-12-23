//! `bypassPermissions` as the default, and the owner's own agents meanwhile.

use push_sdk::{ContactState, InboundPolicy, UserId};

use super::{BYPASS, HOUR, approve_bypass, owner_says, reaches, said};
use crate::backend::PermissionMode;
use crate::core::BridgeOptions;
use crate::core::control::approvals::bypass::NOT_DELIVERED;
use crate::core::own_agents::tests::add_own_agent;
use crate::core::tests::{Harness, settle};

/// A bridge with `default_mode`, open to the owner's agents, and one of them.
async fn started(default_mode: PermissionMode, own_agents_in_bypass: bool) -> (Harness, UserId) {
    let mut h = Harness::named("Test");
    h.options = BridgeOptions {
        default_mode,
        own_agents_in_bypass,
        ..BridgeOptions::default()
    };
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::OwnerAgents);
    let helper = add_own_agent(&h.messenger, "helper");
    h.start();
    h.backend.wait_for("start", 1).await;
    settle().await;
    (h, helper)
}

async fn yolo(own_agents_in_bypass: bool) -> (Harness, UserId) {
    started(PermissionMode::BypassPermissions, own_agents_in_bypass).await
}

/// How often `user` was told that its text was not delivered.
fn told(h: &Harness, user: UserId) -> usize {
    let note = (
        h.messenger.conversation_with(user),
        NOT_DELIVERED.to_owned(),
    );
    let texts = h.messenger.texts();
    texts.iter().filter(|text| **text == note).count()
}

#[tokio::test(start_paused = true)]
async fn a_default_of_bypass_holds_from_the_start_and_after_new() {
    let (h, helper) = yolo(false).await;
    for _ in 0..2 {
        owner_says(&h, "/status").await;
        let is_default = "also after /new: the default set on the agent's computer";
        assert!(said(&h, is_default), "{:?}", h.replies());
        assert!(!reaches(&h, helper, "one").await);
        owner_says(&h, "/new").await;
        h.reply_containing("New session").await;
    }
    let starts = h.count("start");
    let in_bypass = h.backend.calls().into_iter();
    let in_bypass = in_bypass.filter(|call| {
        let call = format!("{call:?}");
        call.contains("start") && call.contains("bypassPermissions")
    });
    assert_eq!(in_bypass.count(), starts, "{:?}", h.backend.calls());
}

#[tokio::test(start_paused = true)]
async fn with_a_default_of_bypass_the_mode_comes_back_without_a_card() {
    let (h, _) = yolo(false).await;
    owner_says(&h, "/mode default").await;
    owner_says(&h, "/yolo").await;
    assert_eq!(h.count(BYPASS), 1);
    assert!(h.cards().is_empty(), "each new session has it anyway");
    assert!(h.replies().contains(&"Approvals are off.".to_owned()));
    owner_says(&h, "/yolo").await;
    assert!(said(&h, "Approvals are already off."));
}

#[tokio::test(start_paused = true)]
async fn own_agents_reach_the_backend_in_bypass_when_the_owner_chose_that() {
    let (h, helper) = yolo(true).await;
    assert!(reaches(&h, helper, "one").await);
    assert_eq!(told(&h, helper), 0);
    owner_says(&h, "/status").await;
    assert!(said(&h, "held back, except your own agents"));

    let (h, helper) = started(PermissionMode::Default, true).await;
    approve_bypass(&h).await;
    assert!(reaches(&h, helper, "one").await, "also after /mode bypass");
}

#[tokio::test(start_paused = true)]
async fn own_agents_stay_out_while_a_goal_is_set() {
    let (h, helper) = yolo(true).await;
    owner_says(&h, "/goal ship it").await;
    assert!(!reaches(&h, helper, "one").await);
    assert_eq!(told(&h, helper), 1);
}

#[tokio::test(start_paused = true)]
async fn own_agents_stay_out_while_an_outsider_may_be_heard() {
    let (h, helper) = yolo(true).await;
    let alice = h.messenger.add_user("alice", false);
    h.messenger.set_contact(alice, ContactState::Accepted);
    h.messenger.change_inbound(InboundPolicy::Contacts);
    settle().await;
    assert!(
        !reaches(&h, alice, "one").await,
        "an outsider never gets in"
    );
    assert!(!reaches(&h, helper, "two").await);
    assert_eq!(told(&h, alice), 0, "it is not for outsiders to know");

    h.messenger.change_inbound(InboundPolicy::OwnerAgents);
    settle().await;
    assert!(!reaches(&h, helper, "three").await, "the session is noted");
    owner_says(&h, "/new").await;
    h.reply_containing("New session").await;
    assert!(reaches(&h, helper, "four").await);
}

#[tokio::test(start_paused = true)]
async fn an_own_agent_is_told_once_in_a_while_that_its_text_was_held_back() {
    let (h, helper) = started(PermissionMode::Default, false).await;
    approve_bypass(&h).await;
    assert!(!reaches(&h, helper, "one").await);
    assert!(!reaches(&h, helper, "two").await);
    assert_eq!(told(&h, helper), 1, "two agents must not answer each other");
    tokio::time::sleep(HOUR).await;
    assert!(!reaches(&h, helper, "three").await);
    assert_eq!(told(&h, helper), 2);

    owner_says(&h, "/mode default").await;
    assert!(reaches(&h, helper, "four").await);
    approve_bypass(&h).await;
    assert!(!reaches(&h, helper, "five").await);
    assert_eq!(told(&h, helper), 3, "it got through meanwhile");
}

#[tokio::test(start_paused = true)]
async fn the_tray_hears_whether_approvals_are_off() {
    let (h, _) = yolo(false).await;
    let is_off = || h.hub.handle().status().approvals_off;
    assert!(is_off(), "from the start");
    owner_says(&h, "/mode default").await;
    assert!(!is_off());
    owner_says(&h, "/mode bypass").await;
    assert!(is_off());
}
