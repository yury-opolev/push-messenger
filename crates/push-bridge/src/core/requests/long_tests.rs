//! Approvals whose text fits on no card: nobody approves what was silently cut.

use std::time::Duration;

use push_sdk::SdkError;
use serde_json::{Value, json};

use crate::backend::{Answer, RequestKind};
use crate::coda::backend::attach::tests::Terminal;
use crate::core::attach_tests::attached_as;
use crate::core::tests::{Harness, settle};
use crate::messenger::{param, template};

pub(super) const APPROVAL: &str = "agent.approval@1";
const PLAN: &str = "agent.plan-approval@1";
/// A card with one button: to reject.
pub(super) const NO_APPROVAL: &str = "agent.question@1";

/// Its dangerous end is far below what a card shows.
fn long_command() -> String {
    let lines: Vec<String> = (1..=300)
        .map(|n| format!("echo \"step {n} of it\""))
        .collect();
    format!("{}\nrm -rf /work/shop", lines.join("\n"))
}

pub(super) async fn session() -> (Harness, Terminal) {
    attached_as(json!({}), |_| {}).await
}

pub(super) async fn asks(terminal: &mut Terminal, params: Value) {
    let method = match &params {
        params if params.get("plan").is_some() => "request/planApproval",
        params if params.get("question").is_some() => "request/question",
        _ => "request/permission",
    };
    terminal
        .says(json!({ "id": "r-1", "method": method, "params": params }))
        .await;
    settle().await;
}

pub(super) fn runs(command: &str) -> Value {
    json!({ "toolName": "bash", "inputPreview": command })
}

/// Template, title and text of each message, in the order of the chat.
pub(super) fn chat(h: &Harness) -> Vec<(String, String, String)> {
    let sent = h.messenger.sent_rich();
    let text = |body: &str| {
        let names = ["text", "details", "plan", "question"];
        names.iter().find_map(|name| param(body, name))
    };
    let read = |(_, body): &(_, String)| {
        let title = param(body, "title").unwrap_or_default();
        (template(body), title, text(body).unwrap_or_default())
    };
    sent.iter().map(read).collect()
}

fn preview(h: &Harness) -> Option<String> {
    let (_, body) = h.messenger.sent_rich().pop()?;
    param(&body, "preview")
}

#[tokio::test(start_paused = true)]
async fn the_whole_text_is_in_the_chat_before_it_can_be_approved() {
    let command = long_command();
    let length = command.chars().count();
    assert_eq!(length, 6_509);
    for (params, title, tpl) in [
        (runs(&command), "bash", APPROVAL),
        (json!({ "plan": command }), "Plan", PLAN),
    ] {
        let (h, mut terminal) = session().await;
        h.messenger.hold_outcomes();
        asks(&mut terminal, params).await;
        h.messenger.release_outcome();
        settle().await;
        assert!(h.cards().is_empty(), "one part is still on its way");
        h.messenger.release_outcomes();
        let card = h.card(1).await;

        let chat = chat(&h);
        let titles: Vec<_> = chat.iter().map(|(_, title, _)| title.as_str()).collect();
        let number = number_of(&chat[0].1);
        let parts = [1, 2].map(|part| format!("{title} {number} ({part}/2)"));
        assert_eq!(titles[..2], parts);
        assert!(titles[2].contains(&number), "{titles:?}");
        assert!(chat[2].2.contains(&number), "{}", chat[2].2);
        assert_eq!(format!("{}{}", chat[0].2, chat[1].2), command);
        assert_eq!(chat[2].0, tpl);
        assert!(chat[2].2.contains("6,509 characters"), "{}", chat[2].2);
        assert!(chat[2].2.contains("2 messages above"), "{}", chat[2].2);
        assert_eq!(preview(&h), None, "no part of it that looks like all");

        h.messenger.release_outcomes();
        h.messenger.answer(card, &["approve"]);
        let result = terminal.hears().await["result"].clone();
        let words = [json!({ "allow": true }), json!({ "approve": true })];
        assert!(words.contains(&result), "{result}");
    }
}

/// The last card has no button that approves, and says where that is possible.
async fn cannot_be_approved(h: &Harness, terminal: &mut Terminal, why: &str) {
    let card = h.card(1).await;
    let cards = h.cards();
    assert_eq!(cards[0].1, NO_APPROVAL, "{why}");
    let text = chat(h).pop().unwrap().2;
    assert!(text.contains(why), "{text}");
    assert!(text.contains("at the computer"), "{text}");

    h.messenger.owner_says("yes");
    terminal.hears_nothing().await;
    assert!(
        h.replies()
            .iter()
            .any(|reply| reply.contains("cannot be approved here"))
    );
    h.messenger.answer(card, &["approve"]);
    terminal.hears_nothing().await;
    h.messenger.answer(card, &["o1"]);
    assert_eq!(terminal.hears().await["result"], json!({ "allow": false }));
}

#[tokio::test(start_paused = true)]
async fn what_did_not_arrive_whole_cannot_be_approved_here() {
    // The server refuses a part.
    let (h, mut terminal) = session().await;
    h.messenger.fail_next_rich(SdkError::Invalid("no".into()));
    asks(&mut terminal, runs(&long_command())).await;
    cannot_be_approved(&h, &mut terminal, "6,509 characters").await;

    // The bridge has no connection.
    let (h, mut terminal) = session().await;
    h.messenger.hold_outcomes();
    asks(&mut terminal, runs(&long_command())).await;
    tokio::time::sleep(Duration::from_secs(50)).await;
    assert!(h.cards().is_empty());
    tokio::time::sleep(Duration::from_secs(15)).await;
    h.messenger.release_outcomes();
    settle().await;
    h.messenger.release_outcomes();
    assert_eq!(h.cards().len(), 1);
    h.messenger.release_outcomes();
    settle().await;
    let card = h.card(1).await;
    assert_eq!(h.cards()[0].1, NO_APPROVAL);
    h.messenger.answer(card, &["o1"]);
    assert_eq!(terminal.hears().await["result"], json!({ "allow": false }));

    // It would fill the chat.
    let (h, mut terminal) = session().await;
    asks(&mut terminal, runs(&long_command().repeat(20))).await;
    assert_eq!(chat(&h).len(), 2, "the beginning and the card");
    let title = chat(&h)[0].1.clone();
    assert_eq!(title, format!("bash {}: the beginning", number_of(&title)));
    cannot_be_approved(&h, &mut terminal, "130,180 characters").await;
}

/// The program says that it sent a part only. An older Coda does not say it: its part has 8 KiB.
#[tokio::test(start_paused = true)]
async fn what_the_program_cut_cannot_be_approved_here() {
    let mut is_cut = runs("echo 1; echo");
    is_cut["isCut"] = json!(true);
    for (params, length) in [(is_cut, "12"), (runs(&"echo 1; ".repeat(1_024)), "8,192")] {
        let (h, mut terminal) = session().await;
        asks(&mut terminal, params).await;
        assert!(chat(&h)[0].2.starts_with("echo 1; "), "what there is");
        cannot_be_approved(&h, &mut terminal, &format!("first {length} characters")).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_is_answered_meanwhile_gets_no_card() {
    let (h, mut terminal) = session().await;
    h.messenger.hold_outcomes();
    asks(&mut terminal, runs(&long_command())).await;
    terminal
        .tells("attach/requestResolved", json!({ "id": "r-1" }))
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    h.messenger.release_outcomes();
    tokio::time::sleep(Duration::from_secs(90)).await;

    assert!(h.cards().is_empty());
    let replies = h.replies();
    assert_eq!(replies.last().unwrap(), "Answered in the terminal.");
}

/// Nobody sits at a computer there.
#[tokio::test(start_paused = true)]
async fn without_a_terminal_the_owner_can_only_reject_it() {
    let h = Harness::started().await;
    h.messenger.fail_next_rich(SdkError::Invalid("no".into()));
    let answer = h.backend.request(RequestKind::Permission {
        tool: "bash".into(),
        preview: long_command(),
    });
    h.card(1).await;
    let text = chat(&h).pop().unwrap().2;
    assert!(text.contains("smaller steps"), "{text}");
    assert!(!text.contains("computer"), "{text}");
    h.messenger.owner_says("yes");
    h.reply_containing("cannot be approved here").await;
    h.messenger.owner_says("no");
    assert_eq!(answer.await, Ok(Answer::Permission(false)));
}

/// The number of the request in the title of a part. Nobody can guess it.
fn number_of(title: &str) -> String {
    let mut words = title.split([' ', ':']);
    let number = words.rfind(|word| word.starts_with('#'));
    let number = number.unwrap_or_else(|| panic!("no number in {title}"));
    assert_eq!(number.len(), 5);
    number.to_owned()
}

/// Several at once do not mix: each has its parts, then its card, and a number of its own.
#[tokio::test(start_paused = true)]
async fn each_long_request_has_its_parts_and_its_card_together() {
    let (h, mut terminal) = session().await;
    for id in ["r-1", "r-2", "r-3"] {
        let params = runs(&format!("{}\necho {id}", long_command()));
        let request = json!({ "id": id, "method": "request/permission", "params": params });
        terminal.says(request).await;
    }
    settle().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let chat = chat(&h);
    assert_eq!(chat.len(), 9);
    let mut numbers = Vec::new();
    for (index, request) in chat.chunks(3).enumerate() {
        let number = number_of(&request[0].1);
        assert_eq!(request[1].1, format!("bash {number} (2/2)"));
        assert!(request[1].2.ends_with(&format!("echo r-{}", index + 1)));
        assert_eq!(request[2].0, APPROVAL);
        assert_eq!(request[2].1, format!("Allow bash {number}?"));
        assert!(request[2].2.contains(&number));
        numbers.push(number);
    }
    numbers.dedup();
    assert!(numbers.len() > 1, "{numbers:?}");
}

const CHOICES: [&str; 2] = ["Allow once", "Refuse"];

/// So Coda asks about the request of another session.
#[tokio::test(start_paused = true)]
async fn a_long_question_is_whole_in_the_chat_too() {
    let text = format!("Session \"Shop\" asks: {} and push", "fix it ".repeat(700));
    let label = format!("Allow it for {}", "a long while ".repeat(10));
    let many: Vec<String> = (1..=11).map(|n| format!("File {n}")).collect();
    for (question, options, answer, expected) in [
        (text.as_str(), json!(CHOICES), "1", "Allow once"),
        ("Allow it?", json!([label, "Refuse"]), "2", "Refuse"),
        (text.as_str(), json!(many), "11", "File 11"),
        (
            text.as_str(),
            json!([]),
            "yes, and tag it",
            "yes, and tag it",
        ),
    ] {
        let (h, mut terminal) = session().await;
        h.messenger.hold_outcomes();
        let params = json!({ "question": question, "options": options, "allowFreeText": true });
        asks(&mut terminal, params).await;
        let before = chat(&h).len();
        h.messenger.release_outcomes();
        settle().await;
        h.messenger.release_outcomes();
        settle().await;
        let chat = chat(&h);
        assert_eq!(chat.len(), before + 1, "the card comes last");
        let above: String = chat[..before]
            .iter()
            .map(|(.., text)| text.as_str())
            .collect();
        assert!(above.starts_with(question), "{above}");
        for option in options.as_array().unwrap() {
            let option = option.as_str().unwrap().trim();
            assert!(above.contains(option) || option.len() < 80, "{option}");
        }
        assert!(chat[before].2.contains("above"), "{}", chat[before].2);

        h.messenger.owner_says(answer);
        let answered = terminal.hears().await;
        assert_eq!(answered["result"], json!({ "answer": expected }));
    }
}

/// Coda up to 0.1.215 cuts the request of another session itself, and says so at its end.
#[tokio::test(start_paused = true)]
async fn a_question_that_is_not_whole_cannot_be_answered_here() {
    let cut = "Session \"Shop\" asks: fix it\n(900 more characters. The terminal shows all of it.)";
    let (h, mut terminal) = session().await;
    asks(
        &mut terminal,
        json!({ "question": cut, "options": ["Red", "Blue"] }),
    )
    .await;
    let card = h.card(1).await;
    let text = chat(&h).pop().unwrap().2;
    assert!(text.contains("at the computer"), "{text}");
    for word in ["yes", "1", "no"] {
        h.messenger.owner_says(word);
        settle().await;
    }
    // Only the "1" is a text for the program.
    let prompt = terminal.hears().await;
    assert_eq!(prompt["params"]["text"], "1");
    terminal.hears_nothing().await;
    assert!(
        h.replies()
            .iter()
            .any(|reply| reply.contains("cannot be answered here"))
    );
    // The card goes, and the terminal still asks.
    h.messenger.answer(card, &["o1"]);
    terminal.hears_nothing().await;

    // The one answer that allows nothing stays.
    let (h, mut terminal) = session().await;
    asks(
        &mut terminal,
        json!({ "question": cut, "options": CHOICES }),
    )
    .await;
    let card = h.card(1).await;
    let text = chat(&h).pop().unwrap().2;
    assert!(
        text.ends_with("allow it at the computer, or refuse it here."),
        "{text}"
    );
    h.messenger.answer(card, &["o2"]);
    terminal.hears_nothing().await;
    h.messenger.answer(card, &["o1"]);
    let answer = terminal.hears().await;
    assert_eq!(answer["result"], json!({ "answer": "Refuse" }));
}

/// A newer Coda says that the text is whole, whatever it looks like.
#[tokio::test(start_paused = true)]
async fn nothing_is_guessed_when_the_program_says_it() {
    let (h, mut terminal) = session().await;
    let mut params = runs(&"echo 1; ".repeat(1_024));
    params["isCut"] = json!(false);
    asks(&mut terminal, params).await;
    h.card(1).await;
    assert_eq!(h.cards()[0].1, APPROVAL);
}

/// The one whose card is there first is answered first.
#[tokio::test(start_paused = true)]
async fn a_short_request_does_not_wait_for_a_long_one() {
    let (h, mut terminal) = session().await;
    h.messenger.hold_outcomes();
    asks(&mut terminal, runs(&long_command())).await;
    let short = json!({ "id": "r-2", "method": "request/permission", "params": runs("ls") });
    terminal.says(short).await;
    settle().await;
    // The card of the short one gets through, and then the parts of the long one.
    assert_eq!(h.cards().len(), 1);
    h.messenger.release_outcomes();
    settle().await;
    h.messenger.release_outcomes();
    settle().await;
    assert_eq!(h.cards().len(), 2);
    for id in ["r-2", "r-1"] {
        h.messenger.owner_says("yes");
        assert_eq!(terminal.hears().await["id"], id);
    }
}

#[tokio::test(start_paused = true)]
async fn hidden_characters_are_shown() {
    for (command, shown) in [
        ("ls\u{202E}fdp.exe", "ls<U+202E>fdp.exe"),
        ("rm a\u{200B}b\rls", "rm a<U+200B>b<U+000D>ls"),
        ("a\r\nb\tc", "a\nb    c"),
        ("echo ❤\u{FE0F} 👨\u{200D}👩", "echo ❤ 👨👩"),
    ] {
        let (h, mut terminal) = session().await;
        asks(&mut terminal, runs(command)).await;
        assert_eq!(h.cards()[0].1, APPROVAL);
        assert_eq!(preview(&h).as_deref(), Some(shown));
    }
    // A secret stays hidden, whatever stands in its name, and then nobody can approve it here. Coda
    // sends the marks itself.
    for command in [
        "export pass\u{200B}word=hunter2",
        "export pass<U+200B>word=hunter2",
    ] {
        let (h, mut terminal) = session().await;
        asks(&mut terminal, runs(command)).await;
        let shown = chat(&h)[0].2.clone();
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("U+200B"), "{shown}");
        assert_eq!(h.cards()[0].1, NO_APPROVAL);
    }
}

/// Coda passes its marks on, and the emoji as they are.
#[tokio::test(start_paused = true)]
async fn what_is_marked_already_is_not_marked_again() {
    for (command, shown) in [
        ("rm a<U+200B>b\u{241B}[1m", "rm a<U+200B>b\u{241B}[1m"),
        (
            "say 1\u{FE0F}\u{20E3} \u{2139}\u{FE0F}",
            "say 1\u{20E3} \u{2139}",
        ),
        ("say ❤\u{FE0F}\u{200D}🔥 👋🏽", "say ❤🔥 👋🏽"),
        ("say ❤\u{FE0F}\u{FE0F}", "say ❤<U+FE0F>"),
    ] {
        let (h, mut terminal) = session().await;
        asks(&mut terminal, runs(command)).await;
        assert_eq!(preview(&h).as_deref(), Some(shown));
    }
}

/// The server takes 120 writes in a minute. Long texts leave room for the cards of others.
#[tokio::test(start_paused = true)]
async fn many_long_requests_keep_below_the_limit_of_the_server() {
    let h = Harness::started().await;
    let long = "echo a b c d e f g h i\n".repeat(3_000);
    let sent = || h.messenger.sent_rich().len();
    let mut answers = Vec::new();
    for _ in 0..8 {
        answers.push(h.backend.request(RequestKind::Permission {
            tool: "bash".into(),
            preview: long.clone(),
        }));
    }
    let mut most = 0;
    for _ in 0..3 {
        let before = sent();
        tokio::time::sleep(Duration::from_secs(59)).await;
        most = most.max(sent() - before);
    }
    assert!(most <= 90, "{most} in a minute");
    tokio::time::sleep(Duration::from_secs(30)).await;
    let cards: Vec<_> = h.cards().into_iter().map(|(_, tpl)| tpl).collect();
    assert_eq!(cards, [APPROVAL; 8], "each one comes");
    drop(answers);
}
