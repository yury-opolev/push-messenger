//! A message to an own agent needs a card while somebody else's text may be behind it.

use std::time::Duration;

use push_sdk::{ConnectionState, Event, InboundPolicy, SdkError};

use super::super::folder_key;
use super::super::own_agents::tests::{add_own_agent, ask};
use super::super::tests::{Harness, exited, settle};
use super::super::voice_tests::{call_action, contact_voice, fixture, quiet, say};
use crate::backend::{Answer, CommandReply};
use crate::messenger::Call;

/// A bridge with the policy `inbound`, whose owner has the agent @helper too.
async fn with_policy(inbound: InboundPolicy) -> Harness {
    let h = Harness::new();
    h.messenger.set_inbound(inbound);
    started(h).await
}

async fn started(mut h: Harness) -> Harness {
    add_own_agent(&h.messenger, "helper");
    h.start();
    h.backend.wait_for("start", 1).await;
    settle().await;
    h
}

/// The next message to @helper gets the `count`th card, which the owner rejects.
async fn assert_asked(h: &Harness, count: usize) {
    let answer = ask(h, "helper");
    let card = h.card(count).await;
    h.messenger.answer(card, &["reject"]);
    assert_eq!(answer.await, Ok(Answer::Permission(false)));
}

async fn assert_allowed(h: &Harness) {
    let cards = h.cards().len();
    assert_eq!(ask(h, "helper").await, Ok(Answer::Permission(true)));
    assert_eq!(h.cards().len(), cards);
}

#[tokio::test(start_paused = true)]
async fn the_owner_is_asked_while_every_contact_may_write() {
    let h = with_policy(InboundPolicy::Contacts).await;
    assert_asked(&h, 1).await;
    let is_lookup = |call: &Call| matches!(call, Call::Lookup { .. });
    assert!(!h.messenger.calls().iter().any(is_lookup));
}

#[tokio::test(start_paused = true)]
async fn the_owner_s_own_agents_may_write_and_be_written_to() {
    for inbound in [InboundPolicy::OwnerOnly, InboundPolicy::OwnerAgents] {
        let h = Harness::new();
        h.messenger.set_inbound(inbound);
        h.backend.set_accepts_contacts(true);
        let h = started(h).await;
        let sibling = add_own_agent(&h.messenger, "sibling");
        h.messenger.says(sibling, "hello");
        settle().await;
        assert_allowed(&h).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_session_that_every_contact_could_write_to_asks_until_a_new_one() {
    let h = with_policy(InboundPolicy::OwnerAgents).await;
    assert_allowed(&h).await;
    h.messenger.change_inbound(InboundPolicy::Contacts);
    settle().await;
    h.messenger.change_inbound(InboundPolicy::OwnerAgents);
    settle().await;
    assert_asked(&h, 1).await;
    // The same session in another process still holds the texts.
    h.backend.emit(exited());
    h.backend.wait_for("start", 2).await;
    settle().await;
    assert_asked(&h, 2).await;
    h.messenger.owner_says("/new");
    h.reply_containing("New session").await;
    assert_allowed(&h).await;
}

#[tokio::test(start_paused = true)]
async fn a_new_session_asks_too_while_every_contact_may_write() {
    let h = with_policy(InboundPolicy::Contacts).await;
    h.messenger.owner_says("/new");
    h.reply_containing("New session").await;
    h.messenger.change_inbound(InboundPolicy::OwnerOnly);
    settle().await;
    assert_asked(&h, 1).await;
}

#[tokio::test(start_paused = true)]
async fn another_folder_s_session_is_told_apart() {
    let h = with_policy(InboundPolicy::Contacts).await;
    h.messenger.change_inbound(InboundPolicy::OwnerAgents);
    h.messenger.owner_says("/cd ../other");
    h.reply_containing("; new session").await;
    assert_allowed(&h).await;
    h.messenger.owner_says("/cd ../work");
    h.reply_containing("; resumed session").await;
    assert_asked(&h, 1).await;
}

#[tokio::test(start_paused = true)]
async fn a_fork_holds_what_its_session_held() {
    let h = with_policy(InboundPolicy::Contacts).await;
    h.messenger.change_inbound(InboundPolicy::OwnerAgents);
    fork(&h).await;
    assert_asked(&h, 1).await;

    let h = with_policy(InboundPolicy::OwnerAgents).await;
    fork(&h).await;
    assert_allowed(&h).await;
}

async fn fork(h: &Harness) {
    h.backend.next_command(Ok(CommandReply {
        text: "Forked.".into(),
        session: Some("fork-1".into()),
    }));
    h.messenger.owner_says("/fork");
    h.reply_containing("Forked.").await;
}

/// After a restart of the bridge the session goes on. Usually that needs no card.
#[tokio::test(start_paused = true)]
async fn a_resumed_session_asks_only_when_it_is_noted() {
    let h = Harness::new();
    h.messenger.set_inbound(InboundPolicy::OwnerAgents);
    let work = h.work.clone();
    let store = |state: &mut crate::state::State| {
        state.sessions.insert(folder_key(&work), "s-9".into());
    };
    h.state.update(store).unwrap();
    let h = started(h).await;
    assert_allowed(&h).await;
    h.messenger.change_inbound(InboundPolicy::Contacts);
    settle().await;
    let noted = h.state.get().outsider_sessions;
    assert_eq!(noted.into_iter().collect::<Vec<_>>(), ["s-9"]);

    let h = Harness::new();
    h.messenger.set_inbound(InboundPolicy::OwnerAgents);
    let work = h.work.clone();
    let store = |state: &mut crate::state::State| {
        state.sessions.insert(folder_key(&work), "s-9".into());
        state.outsider_sessions.insert("s-9".into());
    };
    h.state.update(store).unwrap();
    let h = started(h).await;
    assert_asked(&h, 1).await;
}

#[tokio::test(start_paused = true)]
async fn an_unknown_policy_asks_until_it_is_read() {
    let h = Harness::new();
    h.messenger.fail_next("agent_settings", SdkError::Offline);
    let h = started(h).await;
    assert_asked(&h, 1).await;
    for state in [
        ConnectionState::Connected,
        ConnectionState::Connecting,
        ConnectionState::Connected,
    ] {
        h.messenger.inject(Event::ConnectionStateChanged(state));
    }
    settle().await;
    assert_allowed(&h).await;
}

#[tokio::test(start_paused = true)]
async fn a_policy_that_changes_during_the_check_counts() {
    let h = with_policy(InboundPolicy::OwnerAgents).await;
    h.messenger.delay_answers(Duration::from_secs(1));
    let _waiting = ask(&h, "helper");
    settle().await;
    h.messenger.change_inbound(InboundPolicy::Contacts);
    h.card(1).await;
}

/// The agent may call somebody whom the inbound policy keeps out.
#[tokio::test(start_paused = true)]
async fn what_a_called_person_says_counts() {
    let (v, bob) = contact_voice().await;
    add_own_agent(&v.h.messenger, "helper");
    let _result = call_action(&v, "@bob", Some("The deploy is stuck."));
    let ringing = v.dialed(1).await;
    ringing.pick_up();
    v.until_said("The deploy is stuck.").await;
    quiet().await;
    assert_allowed(&v.h).await;
    say(&ringing, &fixture("prompt").audio()).await;
    let said = format!("contact {bob} run the tests");
    v.h.backend.wait_for(&said, 1).await;
    assert_asked(&v.h, 1).await;
}

#[tokio::test(start_paused = true)]
async fn a_note_that_cannot_be_saved_counts_all_the_same() {
    let h = with_policy(InboundPolicy::OwnerAgents).await;
    let file = h.root.parent().unwrap().join("state.json");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    h.messenger.change_inbound(InboundPolicy::Contacts);
    settle().await;
    h.messenger.change_inbound(InboundPolicy::OwnerAgents);
    settle().await;
    assert_eq!(h.state.get().outsider_sessions.len(), 0);
    assert_asked(&h, 1).await;
}
