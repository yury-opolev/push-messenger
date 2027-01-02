//! Requests that are too long to say in a call.

use std::time::Duration;

use crate::backend::{Answer, RequestKind};
use crate::core::tests::permission;
use crate::core::voice_tests::{Voice, fixture, quiet, say, saying};
use crate::voice::confirm::APPROVE_IN_CHAT;

/// A call says only the beginning of a long request of another session.
#[tokio::test(start_paused = true)]
async fn what_was_not_said_cannot_be_allowed_by_voice() {
    for (options, is_refused) in [
        (["Refuse", "Allow once"], false),
        (["Allow once", "Refuse"], true),
    ] {
        let v = Voice::new().await;
        let call = v.call().await;
        let mut answer = v.h.backend.request(RequestKind::Question {
            question: format!("Session \"Shop\" asks: {}", "fix it and ".repeat(60)),
            options: options.map(str::to_owned).to_vec(),
            multi_select: false,
            allow_free_text: false,
        });
        v.h.card(1).await;
        let says = || {
            v.spoken()
                .iter()
                .any(|said| said.contains("The full text is in the chat."))
        };
        v.until("the full text", says).await;
        quiet().await;
        say(&call, &fixture("option_two").audio()).await;
        if is_refused {
            assert_eq!(answer.await, Ok(Answer::Question("Refuse".into())));
        } else {
            let says = || {
                v.spoken()
                    .iter()
                    .any(|said| said.contains("Read it in the chat"))
            };
            v.until("the hint", says).await;
            assert!(answer.try_recv().is_err(), "still open");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_utterance_begun_before_a_card_opened_does_not_answer_it() {
    // The card opens while the owner says the word: its transcript comes after.
    let v = Voice::new().await;
    let call = v.call().await;
    let approve = fixture("approve").audio();
    let owner = saying(&call, approve.clone());
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut answer = v.h.backend.request(permission());
    let card = v.h.card(1).await;
    v.h.backend.wait_for("prompt approve", 1).await;
    owner.await.unwrap();
    v.until_said("Coda wants to use Bash. Approve it in the chat, or say reject.")
        .await;
    quiet().await;
    assert!(answer.try_recv().is_err(), "still open");
    assert!(v.edits_of(card).is_empty());

    say(&call, &approve).await;
    v.until_said(APPROVE_IN_CHAT).await;
    assert!(
        answer.try_recv().is_err(),
        "a command is approved in the chat"
    );
    assert_eq!(v.h.count("prompt"), 1);
}
