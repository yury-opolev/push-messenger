//! How often a session asks the server who somebody is.

use std::time::Duration;

use push_sdk::{ConnectionState, Contact, ContactState, Event, OtherSession, SdkError, UserId};
use serde_json::json;

use crate::actions::{Action, ActionCode};
use crate::core::attach_tests::{act, attached_as, message, session};
use crate::core::own_agents::tests::add_own_agent;
use crate::core::tests::{Harness, settle};
use crate::messenger::{Call, TestMessenger, server_error};

/// How often the server was asked to find somebody.
fn questions(messenger: &TestMessenger) -> usize {
    let calls = messenger.calls();
    let is_question = |call: &&Call| matches!(call, Call::Lookup { .. } | Call::OtherSessions);
    calls.iter().filter(is_question).count()
}

fn lookups(messenger: &TestMessenger) -> usize {
    let is_lookup = |call: &&Call| matches!(call, Call::Lookup { .. });
    messenger.calls().iter().filter(is_lookup).count()
}

async fn with_a_session() -> (Harness, UserId) {
    let (h, _terminal) = attached_as(json!({}), |_| {}).await;
    let shop = h.messenger.add_session("s-shop", "Shop");
    let listed = OtherSession {
        handle: Some("s-shop".into()),
        ..session(shop, Some(false))
    };
    h.messenger.set_sessions(vec![listed]);
    (h, shop)
}

#[tokio::test(start_paused = true)]
async fn many_messages_to_one_session_ask_once_who_it_is() {
    let (h, shop) = with_a_session().await;
    for _ in 0..60 {
        let sent = act(&h, message("@s-shop")).await;
        assert_eq!(sent.code, ActionCode::Done, "{sent:?}");
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
    assert_eq!(questions(&h.messenger), 1);
    let chat = h.messenger.conversation_with(shop);
    assert_eq!(h.messenger.texts(), vec![(chat, "hello".to_owned()); 60]);

    // A new connection asks again, once.
    for state in [ConnectionState::Connecting, ConnectionState::Connected] {
        h.messenger.inject(Event::ConnectionStateChanged(state));
    }
    settle().await;
    act(&h, message("@s-shop")).await;
    act(&h, message("@S-Shop")).await;
    assert_eq!(questions(&h.messenger), 2);
}

/// The list names them, so the first message asks for nothing.
#[tokio::test(start_paused = true)]
async fn a_session_from_the_list_is_not_looked_up() {
    let (h, _) = with_a_session().await;
    act(&h, Action::ListSessions).await;
    let sent = act(&h, message("@s-shop")).await;
    assert_eq!(sent.code, ActionCode::Done, "{sent:?}");
    assert_eq!(questions(&h.messenger), 1, "the tool itself");
}

/// Somebody who wrote is known, whatever the agent is.
#[tokio::test(start_paused = true)]
async fn whoever_wrote_is_not_looked_up() {
    let (h, mut terminal) = attached_as(json!({}), |_| {}).await;
    let shop = h.messenger.add_session("s-shop", "Shop");
    h.messenger.says_stated(shop, "which version?", false);
    terminal.hears().await;
    act(&h, message("@s-shop")).await;
    assert_eq!(questions(&h.messenger), 0);
}

/// The text goes to the account that had the handle, or nowhere.
#[tokio::test(start_paused = true)]
async fn a_handle_that_changed_hands_does_not_get_the_text() {
    let (h, shop) = with_a_session().await;
    act(&h, message("@s-shop")).await;
    let other = h.messenger.add_user("s-shop", false);
    act(&h, message("@s-shop")).await;
    let chat = h.messenger.conversation_with(shop);
    assert_eq!(h.messenger.texts(), vec![(chat, "hello".to_owned()); 2]);

    // The old account is gone: a clear error, and the next message asks again.
    h.messenger.set_sessions(Vec::new());
    let refused = server_error("user_not_found");
    h.messenger.fail_next("open_direct", refused);
    let gone = act(&h, message("@s-shop")).await;
    assert_eq!(gone.code, ActionCode::NotFound);
    assert_eq!(questions(&h.messenger), 1);
    h.messenger
        .fail_next("open_direct", server_error("not_contact"));
    let stranger = act(&h, message("@s-shop")).await;
    assert_eq!(stranger.code, ActionCode::NotContact);
    assert_eq!(questions(&h.messenger), 2);
    let theirs = h.messenger.conversation_with(other);
    assert!(h.messenger.texts().iter().all(|(chat, _)| *chat != theirs));
}

/// Also when the server refuses the text itself, or the contact ends.
#[tokio::test(start_paused = true)]
async fn a_refused_text_and_an_ended_contact_are_asked_about_again() {
    let (h, shop) = with_a_session().await;
    h.messenger.fail_next("text", server_error("not_contact"));
    let refused = act(&h, message("@s-shop")).await;
    assert_eq!(refused.code, ActionCode::NotContact, "{refused:?}");
    act(&h, message("@s-shop")).await;
    assert_eq!(questions(&h.messenger), 2);
    let ended = Contact::new(shop, ContactState::Blocked);
    h.messenger.inject(Event::ContactChanged(ended));
    settle().await;
    act(&h, message("@s-shop")).await;
    assert_eq!(questions(&h.messenger), 3);
}

/// The entry left for its age or for its place, and the session is still there.
#[tokio::test(start_paused = true)]
async fn an_entry_that_left_comes_back_with_the_next_message() {
    for is_too_old in [true, false] {
        let (h, shop) = with_a_session().await;
        act(&h, message("@s-shop")).await;
        if is_too_old {
            tokio::time::sleep(Duration::from_secs(4 * 3_600)).await;
        } else {
            for index in 0..256 {
                let handle = format!("s-{index}");
                h.messenger.add_session(&handle, "Other");
                act(&h, message(&format!("@{handle}"))).await;
            }
        }
        let before = questions(&h.messenger);
        let chat = h.messenger.conversation_with(shop);
        let texts = || {
            let texts = h.messenger.texts();
            texts.iter().filter(|(to, _)| *to == chat).count()
        };
        for sent in 2..4 {
            let result = act(&h, message("@s-shop")).await;
            assert_eq!(result.code, ActionCode::Done, "{result:?}");
            assert_eq!(texts(), sent);
            assert_eq!(questions(&h.messenger), before + 1, "asked once");
        }
    }
}

/// Nothing is dropped without a word, and nothing goes out twice after the next try.
#[tokio::test(start_paused = true)]
async fn without_the_server_the_agent_hears_that_nothing_was_sent() {
    for (calls, error) in [
        (["other_sessions", "lookup"], SdkError::Offline),
        (["other_sessions", "lookup"], SdkError::Timeout),
        (["open_direct"; 2], SdkError::Offline),
    ] {
        let (h, shop) = with_a_session().await;
        h.messenger.fail_next(calls[0], error.clone());
        if calls[0] != calls[1] {
            h.messenger.fail_next(calls[1], error);
        }
        let failed = act(&h, message("@s-shop")).await;
        assert_eq!(failed.code, ActionCode::Unavailable, "{failed:?}");
        assert_eq!(
            failed.detail,
            "the server cannot be reached, so nothing was sent; you may try again"
        );
        assert_eq!(h.messenger.texts(), []);
        let again = act(&h, message("@s-shop")).await;
        assert_eq!(again.code, ActionCode::Done, "{again:?}");
        tokio::time::sleep(Duration::from_secs(60)).await;
        let chat = h.messenger.conversation_with(shop);
        assert_eq!(h.messenger.texts(), [(chat, "hello".to_owned())]);
    }
}

/// Somebody else can take a handle that became free, so only the own sessions are kept for long.
#[tokio::test(start_paused = true)]
async fn whoever_is_no_own_session_is_looked_up_again_after_a_minute() {
    let (h, _) = with_a_session().await;
    h.messenger.add_user("bob", false);
    add_own_agent(&h.messenger, "helper");
    for handle in ["@bob", "@helper"] {
        let before = lookups(&h.messenger);
        for (pause, asked) in [(0, 1), (59, 1), (2, 2), (30, 2)] {
            tokio::time::sleep(Duration::from_secs(pause)).await;
            act(&h, message(handle)).await;
            assert_eq!(lookups(&h.messenger) - before, asked, "{handle} {pause}");
        }
    }
}

/// The other actions with a handle forget it too when the server refuses them.
#[tokio::test(start_paused = true)]
async fn a_refused_request_group_or_invite_is_asked_about_again() {
    let group = push_sdk::ConversationId::new();
    let invite = Action::Invite {
        group: crate::actions::group_name(group),
        member: "@bob".into(),
    };
    let create = Action::CreateGroup {
        name: "Work".into(),
        members: vec!["@bob".into()],
    };
    let request = Action::RequestContact {
        handle: "@bob".into(),
    };
    for (action, call, code) in [
        (request.clone(), "request_contact", "contact_unavailable"),
        (request, "request_contact", "user_not_found"),
        (create, "create_group", "not_contact"),
        (invite, "add_members", "blocked"),
    ] {
        let h = Harness::started().await;
        h.messenger.add_user("bob", false);
        for asked in 1..3 {
            h.messenger.fail_next(call, server_error(code));
            act(&h, action.clone()).await;
            assert_eq!(lookups(&h.messenger), asked, "{call} {code}");
        }
    }
}

/// The server may have done it, and a second try would do it twice.
#[tokio::test(start_paused = true)]
async fn without_an_answer_a_change_may_have_happened() {
    let group = push_sdk::ConversationId::new();
    let create = Action::CreateGroup {
        name: "Work".into(),
        members: vec!["@bob".into()],
    };
    let invite = Action::Invite {
        group: crate::actions::group_name(group),
        member: "@bob".into(),
    };
    let request = Action::RequestContact {
        handle: "@bob".into(),
    };
    for (action, call) in [
        (create, "create_group"),
        (invite, "add_members"),
        (request, "request_contact"),
    ] {
        for error in [SdkError::Timeout, SdkError::Disconnected] {
            let h = Harness::started().await;
            h.messenger.add_user("bob", false);
            h.messenger.fail_next(call, error.clone());
            let result = act(&h, action.clone()).await;
            assert_ne!(result.code, ActionCode::Done);
            assert_eq!(
                result.detail,
                "the server did not answer, so it is not known whether this was done; \
                 look first or ask your owner, and do not just try again",
                "{call} {error:?}"
            );
        }
        // Nothing went out without a connection.
        let h = Harness::started().await;
        h.messenger.add_user("bob", false);
        h.messenger.fail_next(call, SdkError::Offline);
        let result = act(&h, action).await;
        assert_eq!(result.detail, "the server cannot be reached", "{call}");
    }
}
