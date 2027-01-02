//! A question to a contact that goes out as text: what the backend hears when the server
//! refuses it.

use std::time::Duration;

use push_sdk::{ContactState, InboundPolicy, SdkError, UserId};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::super::tests::{Harness, settle};
use crate::backend::{Answer, BackendEvent, BackendRequest, ContactId, RequestKind, Responder};
use crate::messenger::server_error;

/// A bridge that takes contacts, and the agent @helper, a contact who has written "hi".
async fn with_helper() -> (Harness, UserId) {
    let mut h = Harness::named("Test");
    h.backend.set_accepts_contacts(true);
    h.messenger.set_inbound(InboundPolicy::Contacts);
    h.start();
    settle().await;
    let helper = h.messenger.add_user("helper", true);
    h.messenger.set_contact(helper, ContactState::Accepted);
    h.messenger.says(helper, "hi");
    h.backend.wait_for("contact", 1).await;
    settle().await;
    (h, helper)
}

/// The backend asks `contact` something with `options` options.
fn ask(h: &Harness, contact: UserId, question: &str, options: usize) -> oneshot::Receiver<Answer> {
    let (responder, answer) = Responder::new();
    let kind = RequestKind::Question {
        question: question.into(),
        options: (0..options)
            .map(|index| format!("Option {index}"))
            .collect(),
        multi_select: false,
        allow_free_text: true,
    };
    h.backend.emit(BackendEvent::ContactRequest {
        contact: ContactId(contact.to_string()),
        request: BackendRequest {
            kind,
            is_cut: false,
            responder,
        },
    });
    answer
}

async fn answered_at_once(answer: oneshot::Receiver<Answer>) -> Answer {
    let asked = Instant::now();
    let answer = answer.await.expect("an answer");
    assert!(asked.elapsed() < Duration::from_secs(1), "no timeout");
    answer
}

#[tokio::test(start_paused = true)]
async fn a_question_in_text_that_the_server_refuses_is_declined_at_once() {
    for options in [0, 11] {
        let (h, helper) = with_helper().await;
        h.messenger.fail_next_rich(server_error("rate_limited"));
        let answer = ask(&h, helper, "Which port?", options);
        assert_eq!(answered_at_once(answer).await, Answer::Decline);
        settle().await;
        // Nothing is open any more: what the contact writes next is a message.
        h.messenger.says(helper, "and you?");
        h.backend.wait_for("contact", 2).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_question_that_loses_only_its_last_page_is_declined_too() {
    let (h, helper) = with_helper().await;
    h.messenger.hold_outcomes();
    let answer = ask(&h, helper, &"word ".repeat(1_500), 0);
    settle().await;
    let pages = h.messenger.sent_rich().len();
    assert!(pages >= 2, "{pages}");
    h.messenger.refuse_last(server_error("rate_limited"));
    h.messenger.release_outcomes();
    assert_eq!(answered_at_once(answer).await, Answer::Decline);
}

#[tokio::test(start_paused = true)]
async fn a_question_that_cannot_be_queued_is_declined_at_once() {
    let (h, helper) = with_helper().await;
    h.messenger.fail_next("send_rich", SdkError::Offline);
    let answer = ask(&h, helper, "Which port?", 0);
    assert_eq!(answered_at_once(answer).await, Answer::Decline);
}

#[tokio::test(start_paused = true)]
async fn a_question_in_text_that_arrives_waits_for_its_answer() {
    let (h, helper) = with_helper().await;
    let mut answer = ask(&h, helper, "Which port?", 0);
    settle().await;
    assert!(answer.try_recv().is_err(), "still open");
    h.messenger.says(helper, "8080");
    assert_eq!(
        answered_at_once(answer).await,
        Answer::Question("8080".into())
    );
}

/// A contact gets no parts above a card, so the card says that it is cut.
#[tokio::test(start_paused = true)]
async fn a_question_that_is_cut_says_so() {
    for (question, is_cut, note) in [
        ("Which port?".to_owned(), false, None),
        ("word ".repeat(300), false, Some("It has 1500 characters.")),
        (
            "Which port?".to_owned(),
            true,
            Some("only a part of the question"),
        ),
    ] {
        let (h, helper) = with_helper().await;
        let (responder, _answer) = Responder::new();
        let kind = RequestKind::Question {
            question: question.clone(),
            options: vec!["80".into(), "443".into()],
            multi_select: false,
            allow_free_text: true,
        };
        h.backend.emit(BackendEvent::ContactRequest {
            contact: ContactId(helper.to_string()),
            request: BackendRequest {
                kind,
                is_cut,
                responder,
            },
        });
        h.card(1).await;
        let (_, body) = h.messenger.sent_rich().pop().unwrap();
        let shown = crate::messenger::param(&body, "question").unwrap();
        match note {
            None => assert_eq!(shown, question),
            Some(note) => assert!(shown.contains(note), "{shown}"),
        }
        assert!(shown.chars().count() <= 1_000);
    }
}
