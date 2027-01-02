//! What the devices of a person hear of their sessions while the app is closed
//! (docs/web-push.md). No push leaves this machine: the way to the push service is a proxy that
//! does not exist, and message-svc counts each push that it tried.

use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};

use crate::{Home, Program, common};

/// The example key of RFC 8291, appendix A. Everybody knows it, so no server uses it.
const PRIVATE_KEY: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgyfWPiYE+n46HLnH0
KqZOF1fJJU3MYrct3AELtAQ+oRyhRANCAAT+M/SrDepxkU21WCP3O1SUj0EwbZIH
Mtu5pZpTKGSCIA5Zent7wmC6HCJ5mFgJkuk5cwAvMBKiiujwa7t45ewP
-----END PRIVATE KEY-----
";
const PUBLIC_KEY: &str =
    "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
const PUSH: &str = "/v1/devices/current/push";
/// Longer than the bridge waits for more work, and than two ends of work are apart.
const LATER: Duration = Duration::from_secs(7);

async fn home() -> Home {
    let (mut datastores, containers) = common::calls_datastores().await;
    let settings = [
        ("PUSH_WEB_PUSH_ENABLED", "true"),
        ("PUSH_WEB_PUSH_SUBJECT", "https://push.example.com"),
        ("PUSH_WEB_PUSH_PRIVATE_KEY", PRIVATE_KEY),
        ("PUSH_WEB_PUSH_PROXY", "http://127.0.0.1:9"),
    ];
    let settings = settings.map(|(name, value)| (name.to_owned(), value.to_owned()));
    datastores.message_svc.extend(settings);
    Home::on((datastores, containers)).await
}

/// How many pushes of each kind were tried or left out: questions, ends of work and messages.
#[derive(Debug, PartialEq, Eq)]
struct Pushes {
    questions: u64,
    finished: u64,
    messages: u64,
    capped: u64,
}

impl Home {
    /// The app on the device of the token subscribes, with the choices in `more`.
    async fn subscribe(&self, messages: bool, more: Value) {
        let mut body = json!({
            "endpoint": "https://fcm.googleapis.com/fcm/send/a-phone",
            "p256dh": PUBLIC_KEY, "auth": "AAAAAAAAAAAAAAAAAAAAAQ",
            "calls": false, "missed_calls": false, "messages": messages,
        });
        for (name, choice) in more.as_object().unwrap() {
            body[name] = choice.clone();
        }
        self.call(Method::PUT, PUSH, body).await;
    }

    /// The choices about questions, ends of work and messages.
    async fn choices(&self) -> [bool; 3] {
        let state = self.call(Method::GET, PUSH, Value::Null).await;
        ["session_questions", "session_finished", "session_messages"]
            .map(|name| state[name].as_bool().unwrap())
    }

    async fn pushes(&self) -> Pushes {
        let metrics = reqwest::get(&self.stack.metrics_url).await.unwrap();
        let metrics = metrics.text().await.unwrap();
        let count = |kind: &str, service: &str| -> u64 {
            let start =
                format!("push_web_push_messages_total{{kind=\"{kind}\",service=\"{service}\"");
            let lines = metrics.lines().filter(|line| line.starts_with(&start));
            lines
                .map(|line| line.rsplit(' ').next().unwrap().parse::<u64>().unwrap())
                .sum()
        };
        Pushes {
            questions: count("session_question", "google"),
            finished: count("session_finished", "google"),
            messages: count("message", "google"),
            capped: count("message", "none"),
        }
    }

    /// These come, and nothing more. A push counts after its second try, which takes a while.
    async fn pushed(&self, questions: u64, finished: u64, messages: u64) {
        for _ in 0..40 {
            let pushes = self.pushes().await;
            let wanted = [questions, finished, messages];
            let came = [pushes.questions, pushes.finished, pushes.messages];
            if came
                .iter()
                .zip(wanted)
                .all(|(came, wanted)| *came >= wanted)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        tokio::time::sleep(LATER).await;
        let pushes = self.pushes().await;
        let now = (pushes.questions, pushes.finished, pushes.messages);
        assert_eq!(now, (questions, finished, messages));
    }
}

fn event(name: &str, params: Value) -> Value {
    json!({ "method": name, "params": params })
}

impl Program {
    async fn begins(&mut self, turn: &str) {
        let begun = json!({ "turnId": turn, "phase": "responding" });
        self.says(event("event/activity", begun)).await;
    }

    async fn writes(&mut self, text: &str) {
        let delta = json!({ "delta": text });
        self.says(event("event/assistantText", delta)).await;
    }

    async fn ends_turn(&mut self, turn: &str, interrupted: bool) {
        let ended = json!({ "turnId": turn, "interrupted": interrupted });
        self.says(event("event/turnEnded", ended)).await;
    }

    async fn began(&mut self, origin: &str, text: &str) {
        let prompt = json!({ "origin": origin, "text": text });
        self.says(event("attach/prompt", prompt)).await;
    }

    /// The prompt that the program got runs, and its turn ends.
    async fn works(&mut self, turn: &str, origin: &str) {
        let prompt = self.hears("session/prompt").await;
        let text = prompt["params"]["text"].as_str().unwrap().to_owned();
        self.began(origin, &text).await;
        self.begins(turn).await;
        self.writes("Done.").await;
        self.ends_turn(turn, false).await;
        self.answers(&prompt, json!({ "ok": true })).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_app_hears_of_questions_and_of_the_end_of_work() {
    let home = home().await;
    let chosen = json!({
        "session_questions": true, "session_finished": true, "session_messages": false,
    });
    home.subscribe(true, chosen).await;
    let mut alpha = home.attach("Alpha").await;
    let chat = home.owner.chat("Alpha").await;
    let ask = |text: &str| home.owner.client.send(chat, text).unwrap();

    ask("go on");
    alpha.works("t1", "remote").await;
    home.pushed(0, 1, 0).await;

    // A question, and its answer: the work that ends later is told.
    ask("deploy it");
    let prompt = alpha.hears("session/prompt").await;
    alpha.began("remote", "deploy it").await;
    alpha.begins("t2").await;
    let params = json!({ "toolName": "Bash", "inputPreview": "deploy" });
    let request = json!({ "id": "r-1", "method": "request/permission", "params": params });
    alpha.says(request).await;
    home.pushed(1, 1, 0).await;
    ask("yes");
    tokio::time::sleep(LATER).await;
    alpha.ends_turn("t2", false).await;
    alpha.answers(&prompt, json!({ "ok": true })).await;
    home.pushed(1, 2, 0).await;

    // A question with too many options for a card.
    ask("which file?");
    let prompt = alpha.hears("session/prompt").await;
    alpha.began("remote", "which file?").await;
    alpha.begins("t2b").await;
    let options: Vec<String> = (1..=11).map(|number| format!("File {number}")).collect();
    let params = json!({ "question": "Which one?", "options": options });
    alpha
        .says(json!({ "id": "q-1", "method": "request/question", "params": params }))
        .await;
    home.pushed(2, 2, 0).await;
    alpha.ends_turn("t2b", true).await;
    alpha
        .answers(&prompt, json!({ "ok": true, "interrupted": true }))
        .await;
    let gone = json!({ "id": "q-1" });
    alpha.says(event("attach/requestResolved", gone)).await;

    // Work that the person stopped.
    alpha.begins("t3").await;
    alpha.ends_turn("t3", true).await;
    // Two turns that follow each other are one piece of work.
    for turn in ["t4", "t5"] {
        alpha.begins(turn).await;
        alpha.ends_turn(turn, false).await;
    }
    home.pushed(2, 3, 0).await;

    // Another session asks for the work.
    let beta = home.attach("Beta").await;
    let list = beta.uses("list_sessions", json!({})).await;
    let to = crate::handle_of(&list, "Alpha");
    let message = json!({ "to": to, "text": "which version?" });
    beta.uses("send_message", message).await;
    alpha.works("t6", "agent").await;
    home.pushed(2, 3, 0).await;

    // Work that an error ends.
    ask("once more");
    let prompt = alpha.hears("session/prompt").await;
    // As Coda's terminal: the model refused the first request, so nothing came before the end.
    alpha.began("remote", "once more").await;
    let complete = json!({ "interrupted": false });
    alpha.says(event("event/turnComplete", complete)).await;
    let failed = json!({ "ok": false, "error": "LLM error: no credit" });
    alpha.answers(&prompt, failed).await;
    home.pushed(2, 4, 0).await;
    alpha.ends().await;
    beta.ends().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_app_keeps_the_choices_and_each_message_is_one_of_them() {
    let home = home().await;
    home.subscribe(true, json!({})).await;
    assert_eq!(home.choices().await, [true, true, false]);
    home.subscribe(false, json!({})).await;
    assert_eq!(home.choices().await, [false, false, false]);
    let chosen = json!({
        "session_questions": false, "session_finished": false, "session_messages": true,
    });
    home.subscribe(false, chosen).await;
    home.subscribe(true, json!({})).await;
    assert_eq!(home.choices().await, [false, false, true]);

    let mut alpha = home.attach("Alpha").await;
    let chat = home.owner.chat("Alpha").await;
    home.owner.client.send(chat, "go on").unwrap();
    alpha.works("t1", "remote").await;
    home.pushed(0, 0, 1).await;
    home.owner.client.send(chat, "and again").unwrap();
    alpha.works("t2", "remote").await;
    home.pushed(0, 0, 1).await;
    assert!(home.pushes().await.capped > 0);

    home.owner.reads(chat, "Done.").await;
    alpha.ends().await;
}

/// As Coda's terminal: it says that a prompt began, and then nothing until the first output.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_first_output_ends_no_work() {
    let home = home().await;
    let chosen = json!({
        "session_questions": true, "session_finished": true, "session_messages": false,
    });
    home.subscribe(true, chosen).await;
    let mut alpha = home.attach("Alpha").await;
    let chat = home.owner.chat("Alpha").await;
    let complete = || event("event/turnComplete", json!({ "interrupted": false }));

    for (first, second) in [("agent", "agent"), ("terminal", "terminal")] {
        for origin in [first, second] {
            alpha.began(origin, "go on").await;
            tokio::time::sleep(Duration::from_secs(4)).await;
            alpha.writes("Done.").await;
            alpha.says(complete()).await;
        }
        home.pushed(0, 0, 0).await;
    }

    home.owner.client.send(chat, "my order").unwrap();
    let prompt = alpha.hears("session/prompt").await;
    alpha.began("remote", "my order").await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    alpha.writes("Done.").await;
    alpha.says(complete()).await;
    alpha.answers(&prompt, json!({ "ok": true })).await;
    alpha.began("agent", "and mine").await;
    home.pushed(0, 0, 0).await;
    alpha.writes("Done.").await;
    alpha.says(complete()).await;
    home.pushed(0, 1, 0).await;

    // A background task ends after the turn, and the session begins a silent turn about it.
    let task = json!({ "taskId": "build", "description": "build", "mode": "background" });
    alpha.began("schedule", "build it").await;
    alpha.writes("I start it.").await;
    alpha.says(event("event/taskStarted", task.clone())).await;
    alpha.says(complete()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    alpha.says(event("event/taskCompleted", task)).await;
    let items = json!([{ "id": "m1", "seq": 1, "source": "taskCompletion", "taskId": "build" }]);
    let delivered = json!({ "turnId": "own", "items": items });
    alpha
        .says(event("event/agentMessageDelivered", delivered))
        .await;
    home.pushed(0, 1, 0).await;
    alpha.began("agent", "which version?").await;
    alpha.writes("Built.").await;
    alpha.says(complete()).await;
    home.pushed(0, 2, 0).await;

    // A stop before the first output.
    home.owner.client.send(chat, "one more").unwrap();
    let prompt = alpha.hears("session/prompt").await;
    alpha.began("remote", "one more").await;
    home.owner.client.send(chat, "/stop").unwrap();
    let stop = alpha.hears("session/interrupt").await;
    alpha.answers(&stop, json!({ "ok": true })).await;
    let complete = json!({ "interrupted": true });
    alpha.says(event("event/turnComplete", complete)).await;
    alpha
        .answers(&prompt, json!({ "ok": true, "interrupted": true }))
        .await;
    home.owner.reads(chat, "(stopped)").await;
    home.pushed(0, 2, 0).await;
    alpha.ends().await;
}

/// Alpha asks Beta for a part of the person's work, and Beta answers after a while.
#[tokio::test(flavor = "multi_thread")]
async fn work_of_two_sessions_is_told_once() {
    let home = home().await;
    let chosen = json!({
        "session_questions": true, "session_finished": true, "session_messages": false,
    });
    home.subscribe(true, chosen).await;
    let mut alpha = home.attach("Alpha").await;
    let mut beta = home.attach("Beta").await;
    let chat = home.owner.chat("Alpha").await;
    let complete = || event("event/turnComplete", json!({ "interrupted": false }));

    home.owner.client.send(chat, "ask Beta").unwrap();
    let prompt = alpha.hears("session/prompt").await;
    alpha.began("remote", "ask Beta").await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    alpha.writes("I ask it.").await;
    let list = alpha.uses("list_sessions", json!({})).await;
    let message = json!({ "to": crate::handle_of(&list, "Beta"), "text": "which version?" });
    alpha.uses("send_message", message).await;
    alpha.says(complete()).await;
    alpha.answers(&prompt, json!({ "ok": true })).await;

    let asked = beta.hears("session/prompt").await;
    beta.began("agent", "which version?").await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    beta.writes("Version 2.").await;
    let list = beta.uses("list_sessions", json!({})).await;
    let message = json!({ "to": crate::handle_of(&list, "Alpha"), "text": "version 2" });
    beta.uses("send_message", message).await;
    beta.says(complete()).await;
    beta.answers(&asked, json!({ "ok": true })).await;
    home.pushed(0, 0, 0).await;

    let answer = alpha.hears("session/prompt").await;
    alpha.began("agent", "version 2").await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    alpha.writes("It is version 2.").await;
    alpha.says(complete()).await;
    alpha.answers(&answer, json!({ "ok": true })).await;
    tokio::time::sleep(Duration::from_secs(100)).await;
    home.pushed(0, 0, 0).await;
    tokio::time::sleep(Duration::from_secs(15)).await;
    home.pushed(0, 1, 0).await;
    alpha.ends().await;
    beta.ends().await;
}

/// The phone rings once, for the card. By then the whole text is in the chat.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_approval_is_whole_in_the_chat_and_rings_once() {
    let home = home().await;
    let chosen = json!({
        "session_questions": true, "session_finished": true, "session_messages": false,
    });
    home.subscribe(true, chosen).await;
    let mut alpha = home.attach("Alpha").await;
    let chat = home.owner.chat("Alpha").await;
    home.owner.client.send(chat, "clean up").unwrap();
    alpha.hears("session/prompt").await;
    alpha.began("remote", "clean up").await;
    alpha.begins("t1").await;
    let lines: Vec<String> = (1..=900).map(|n| format!("echo step {n}")).collect();
    let command = format!("{}\nrm -rf build", lines.join("\n"));
    let params = json!({ "toolName": "Bash", "inputPreview": command });
    let request = json!({ "id": "r-1", "method": "request/permission", "params": params });
    alpha.says(request).await;
    let card = home.owner.reads(chat, "agent.approval@1").await;
    let parts: Vec<Value> = home
        .owner
        .messages(chat)
        .iter()
        .filter(|message| message.seq < card.seq)
        .filter_map(|message| serde_json::from_str(message.body.as_deref()?).ok())
        .filter(|body: &Value| body["params"]["title"].as_str().is_some_and(is_part))
        .collect();
    let text: String = parts
        .iter()
        .map(|part| part["params"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(text, command, "{parts:?}");
    home.pushed(1, 0, 0).await;
    home.owner.client.send(chat, "yes").unwrap();
    assert_eq!(alpha.next_answer().await, json!({ "allow": true }));

    // The program has only a part: nobody can approve that from the phone.
    let params = json!({ "toolName": "Bash", "inputPreview": "rm -rf", "isCut": true });
    let request = json!({ "id": "r-2", "method": "request/permission", "params": params });
    alpha.says(request).await;
    home.owner.reads(chat, "cannot be approved here").await;
    home.pushed(2, 0, 0).await;
    home.owner.client.send(chat, "no").unwrap();
    assert_eq!(alpha.next_answer().await, json!({ "allow": false }));
    alpha.ends().await;
}

fn is_part(title: &str) -> bool {
    title.starts_with("Bash #")
}
