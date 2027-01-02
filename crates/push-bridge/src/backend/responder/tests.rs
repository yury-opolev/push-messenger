use super::*;

/// Requests carry the agent's text, and a log line may show one.
#[test]
fn a_shown_request_names_the_tool_and_keeps_its_text() {
    let (responder, _answer) = Responder::new();
    let kind = RequestKind::Permission {
        tool: "run_command".into(),
        preview: "echo hunter2".into(),
    };
    let shown = format!(
        "{:?}",
        BackendRequest {
            kind,
            is_cut: false,
            responder
        }
    );
    assert!(shown.contains("run_command"), "{shown}");
    assert!(shown.ends_with("responder: Responder }"), "{shown}");
    assert!(!shown.contains("hunter2"), "{shown}");
}

#[tokio::test]
async fn an_answer_arrives_once_and_a_dropped_responder_declines() {
    let (responder, answer) = Responder::new();
    responder.answer(Answer::Permission(true));
    assert_eq!(answer.await, Ok(Answer::Permission(true)));

    let (responder, answer) = Responder::new();
    drop(responder);
    assert!(answer.await.is_err());

    let (responder, answer) = Responder::new();
    assert!(!responder.is_withdrawn());
    drop(answer);
    assert!(responder.is_withdrawn());
    responder.answer(Answer::Permission(true));
}
