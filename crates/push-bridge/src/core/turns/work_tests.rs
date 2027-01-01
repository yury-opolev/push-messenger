//! When a session tells its owner that its work ended.

use std::time::Duration;

use push_sdk::{ConnectionState, Event};
use serde_json::{Value, json};

use crate::backend::{BackendEvent, RequestKind, TurnSource};
use crate::coda::backend::attach::tests::Terminal;
use crate::core::attach_tests::attached_as;
use crate::core::own_agents::tests::add_own_agent;
use crate::core::tests::{Harness, settle};

/// A little longer than the bridge waits for work that goes on at once.
const A_MOMENT: Duration = Duration::from_secs(4);

struct Scene {
    h: Harness,
    terminal: Terminal,
}

impl Scene {
    async fn new() -> Self {
        let (h, terminal) = attached_as(json!({}), |_| {}).await;
        Self { h, terminal }
    }

    async fn asked_by(&mut self, origin: &str) {
        let prompt = json!({ "origin": origin, "text": "go on" });
        self.terminal.tells("attach/prompt", prompt).await;
    }

    async fn begins(&mut self, turn: &str) {
        let activity = json!({ "turnId": turn, "phase": "thinking" });
        self.terminal.tells("event/activity", activity).await;
        settle().await;
    }

    async fn ends(&mut self, turn: &str, interrupted: bool) {
        let ended = json!({ "turnId": turn, "interrupted": interrupted });
        self.terminal.tells("event/turnEnded", ended).await;
        settle().await;
    }

    async fn works(&mut self, turn: &str, seconds: u64) {
        self.begins(turn).await;
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        self.ends(turn, false).await;
    }

    async fn task(&mut self, event: &str, id: &str) {
        let task = json!({ "taskId": id, "description": "build", "background": true });
        self.terminal.tells(event, task).await;
        settle().await;
    }

    /// How often the owner was told, once nothing goes on.
    async fn told(&self) -> usize {
        tokio::time::sleep(A_MOMENT).await;
        self.h.messenger.ends()
    }

    /// The owner writes in the chat, and the program takes the prompt.
    async fn owner_asks(&mut self) -> Value {
        self.h.messenger.owner_says("go on");
        let prompt = self.terminal.hears().await;
        assert_eq!(prompt["method"], "session/prompt");
        prompt
    }

    async fn answers(&mut self, prompt: &Value) {
        let answer = json!({ "id": prompt["id"], "result": { "ok": true } });
        self.terminal.says(answer).await;
        settle().await;
    }
}

#[tokio::test(start_paused = true)]
async fn work_from_the_chat_is_always_told() {
    for says_what_begins in [true, false] {
        let mut scene = Scene::new().await;
        let prompt = scene.owner_asks().await;
        if says_what_begins {
            scene.asked_by("remote").await;
        }
        scene.works("t1", 1).await;
        assert_eq!(scene.h.messenger.ends(), 0, "work may go on at once");
        scene.answers(&prompt).await;

        assert_eq!(scene.told().await, 1, "{says_what_begins}");
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(scene.told().await, 1);
    }
}

#[tokio::test(start_paused = true)]
async fn work_from_the_terminal_is_told_after_a_minute() {
    for (seconds, told) in [(50, 0), (61, 1)] {
        let mut scene = Scene::new().await;
        scene.asked_by("terminal").await;
        scene.works("t1", seconds).await;

        assert_eq!(scene.told().await, told, "{seconds} s");
    }
}

/// The owner wrote into the turn from the chat.
#[tokio::test(start_paused = true)]
async fn a_text_from_the_chat_makes_work_of_the_terminal_worth_telling() {
    let mut scene = Scene::new().await;
    scene.asked_by("terminal").await;
    scene.begins("t1").await;
    scene.h.messenger.owner_says("and the tests");
    let steer = scene.terminal.hears().await;
    assert_eq!(steer["method"], "session/steer");
    let taken = json!({ "id": steer["id"], "result": { "ok": true } });
    scene.terminal.says(taken).await;
    settle().await;
    scene.ends("t1", false).await;

    assert_eq!(scene.told().await, 1);
}

#[tokio::test(start_paused = true)]
async fn work_for_another_session_is_not_told() {
    let mut scene = Scene::new().await;
    let sibling = add_own_agent(&scene.h.messenger, "s-one");
    scene.h.messenger.says(sibling, "which version?");
    let prompt = scene.terminal.hears().await;
    assert_eq!(prompt["params"]["origin"], "agent");
    scene.asked_by("agent").await;
    scene.works("t1", 300).await;
    scene.answers(&prompt).await;

    assert_eq!(scene.told().await, 0);
    // The next work is another one.
    scene.asked_by("terminal").await;
    scene.works("t2", 61).await;
    assert_eq!(scene.told().await, 1);
}

#[tokio::test(start_paused = true)]
async fn what_the_session_does_by_itself_is_told() {
    let mut scene = Scene::new().await;
    scene.works("t1", 1).await;
    assert_eq!(scene.told().await, 1);

    scene.asked_by("schedule").await;
    scene.works("t2", 1).await;
    assert_eq!(scene.told().await, 2);
}

#[tokio::test(start_paused = true)]
async fn a_task_of_another_session_is_told_to_nobody() {
    let mut scene = Scene::new().await;
    scene.asked_by("agent").await;
    scene.begins("t1").await;
    scene.task("event/taskStarted", "theirs").await;
    scene.ends("t1", false).await;
    scene.asked_by("terminal").await;
    scene.begins("t2").await;
    scene.task("event/taskStarted", "own").await;
    scene.ends("t2", false).await;
    assert_eq!(scene.told().await, 0);

    scene.task("event/taskCompleted", "theirs").await;
    scene.works("t3", 1).await;
    assert_eq!(scene.told().await, 0);

    scene.task("event/taskCompleted", "own").await;
    scene.works("t4", 1).await;
    assert_eq!(scene.told().await, 1);
}

#[tokio::test(start_paused = true)]
async fn work_that_the_person_stopped_is_not_told() {
    let mut scene = Scene::new().await;
    scene.asked_by("remote").await;
    scene.begins("t1").await;
    scene.ends("t1", true).await;

    assert_eq!(scene.told().await, 0);
}

/// The second turn is short and came from the terminal, but the first one still counts.
#[tokio::test(start_paused = true)]
async fn work_that_goes_on_at_once_is_told_once_at_its_end() {
    let mut scene = Scene::new().await;
    scene.asked_by("remote").await;
    scene.works("t1", 1).await;
    scene.asked_by("terminal").await;
    scene.works("t2", 10).await;
    assert_eq!(scene.h.messenger.ends(), 0);

    assert_eq!(scene.told().await, 1);
}

#[tokio::test(start_paused = true)]
async fn an_open_question_is_enough_and_an_answered_one_is_not() {
    let mut scene = Scene::new().await;
    scene.asked_by("remote").await;
    scene.begins("t1").await;
    scene.terminal.asks(json!("r-1")).await;
    scene.h.card(1).await;
    scene.ends("t1", false).await;
    assert_eq!(scene.told().await, 0, "the card is open");

    let mut scene = Scene::new().await;
    scene.asked_by("remote").await;
    scene.begins("t1").await;
    scene.terminal.asks(json!("r-1")).await;
    scene.h.card(1).await;
    scene.h.messenger.owner_says("yes");
    assert_eq!(scene.terminal.hears().await["id"], "r-1");
    tokio::time::sleep(Duration::from_secs(10)).await;
    scene.ends("t1", false).await;
    assert_eq!(scene.told().await, 1, "the card was answered");
}

/// No card can hold these, so they go out as a text. The person hears of them all the same.
#[tokio::test(start_paused = true)]
async fn a_question_without_a_card_is_told_as_a_question() {
    let many: Vec<String> = (1..=11).map(|number| format!("File {number}")).collect();
    for (options, answer, told) in [
        (many, "3", 1),
        (Vec::new(), "all", 1),
        (vec!["A".into()], "1", 0),
    ] {
        let mut scene = Scene::new().await;
        scene.asked_by("remote").await;
        scene.begins("t1").await;
        let params = json!({ "question": "Which one?", "options": options });
        let question = json!({ "id": "q-1", "method": "request/question", "params": params });
        scene.terminal.says(question).await;
        assert_eq!(scene.told().await, 0);
        assert_eq!(scene.h.messenger.asked(), told, "{answer}");

        scene.h.messenger.owner_says(answer);
        assert_eq!(scene.terminal.hears().await["id"], "q-1");
        scene.ends("t1", false).await;
        assert_eq!(scene.told().await, 1);
        assert_eq!(scene.h.messenger.asked(), told);
    }
}

/// A subagent that came and went inside a turn says nothing about a later turn.
#[tokio::test(start_paused = true)]
async fn a_task_that_ended_in_its_own_turn_leaves_no_mark() {
    let mut scene = Scene::new().await;
    scene.asked_by("agent").await;
    scene.begins("t1").await;
    scene.task("event/taskStarted", "theirs").await;
    scene.ends("t1", false).await;
    scene.asked_by("terminal").await;
    scene.begins("t2").await;
    scene.task("event/taskStarted", "subagent").await;
    scene.task("event/taskCompleted", "subagent").await;
    scene.ends("t2", false).await;
    assert_eq!(scene.told().await, 0);

    scene.task("event/taskCompleted", "theirs").await;
    scene.works("t3", 1).await;

    assert_eq!(scene.told().await, 0);
}

#[tokio::test(start_paused = true)]
async fn an_error_that_ends_the_work_is_told_once() {
    for has_begun in [true, false] {
        let mut scene = Scene::new().await;
        let prompt = scene.owner_asks().await;
        if has_begun {
            scene.works("t1", 1).await;
        }
        let error = json!({ "code": -32000, "message": "LLM error: no credit" });
        let failed = json!({ "id": prompt["id"], "error": error });
        scene.terminal.says(failed).await;
        settle().await;

        assert_eq!(scene.told().await, 1, "{has_begun}");
    }
}

/// What Coda's terminal sends: no activity and no end of a turn, only what the model writes and
/// `event/turnComplete`. So nothing comes before the end when the first request fails.
impl Scene {
    async fn completes(&mut self, interrupted: bool) {
        let complete = json!({ "interrupted": interrupted });
        self.terminal.tells("event/turnComplete", complete).await;
        settle().await;
    }

    async fn is_done(&mut self, prompt: &Value, result: Value) {
        let answer = json!({ "id": prompt["id"], "result": result });
        self.terminal.says(answer).await;
        settle().await;
    }
}

#[tokio::test(start_paused = true)]
async fn work_whose_first_request_fails_is_told() {
    // Without a provider the engine answers before a turn begins.
    for has_turn in [true, false] {
        let mut scene = Scene::new().await;
        for count in 1..=2 {
            let prompt = scene.owner_asks().await;
            scene.asked_by("remote").await;
            if has_turn {
                scene.completes(false).await;
            }
            let failed = json!({ "ok": false, "error": "LLM error: no credit" });
            scene.is_done(&prompt, failed).await;

            assert_eq!(scene.told().await, count, "{has_turn}");
        }
        let replies = scene.h.replies();
        let errors = replies.iter().filter(|reply| reply.contains("no credit"));
        assert_eq!(errors.count(), 2, "{replies:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn work_without_any_output_says_nothing_about_the_next_one() {
    for (origin, interrupted) in [("remote", true), ("terminal", true), ("terminal", false)] {
        let mut scene = Scene::new().await;
        let prompt = if origin == "remote" {
            Some(scene.owner_asks().await)
        } else {
            None
        };
        scene.asked_by(origin).await;
        scene.completes(interrupted).await;
        if let Some(prompt) = prompt {
            let stopped = json!({ "ok": true, "interrupted": true });
            scene.is_done(&prompt, stopped).await;
        }
        assert_eq!(scene.told().await, 0, "{origin}");

        scene.asked_by("agent").await;
        let text = json!({ "delta": "Version 2." });
        scene.terminal.tells("event/assistantText", text).await;
        tokio::time::sleep(Duration::from_secs(61)).await;
        scene.completes(false).await;
        assert_eq!(scene.told().await, 0, "{origin}");
    }
}

impl Scene {
    /// A prompt as Coda's terminal runs it: nothing comes before the first output.
    async fn runs(&mut self, origin: &str, [silent, writing]: [u64; 2]) {
        self.asked_by(origin).await;
        tokio::time::sleep(Duration::from_secs(silent)).await;
        let text = json!({ "delta": "Done." });
        self.terminal.tells("event/assistantText", text).await;
        tokio::time::sleep(Duration::from_secs(writing)).await;
        self.completes(false).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_first_output_ends_no_work() {
    for (first, second, told) in [
        ("agent", "agent", 0),
        ("terminal", "terminal", 0),
        ("remote", "agent", 1),
    ] {
        let mut scene = Scene::new().await;
        scene.runs(first, [4, 1]).await;
        scene.asked_by(second).await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(scene.h.messenger.ends(), 0, "{first}, {second}: it works");
        let text = json!({ "delta": "Done." });
        scene.terminal.tells("event/assistantText", text).await;
        scene.completes(false).await;

        assert_eq!(scene.told().await, told, "{first}, {second}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_minute_of_the_terminal_counts_from_the_prompt() {
    for (times, told) in [([55, 10], 1), ([30, 10], 0)] {
        let mut scene = Scene::new().await;
        scene.runs("terminal", times).await;

        assert_eq!(scene.told().await, told, "{times:?}");
    }
}

/// The turn of the first prompt ended. Each way in which the second one can end without a turn.
#[tokio::test(start_paused = true)]
async fn a_prompt_that_ends_without_a_turn_holds_nothing_back() {
    for answer in [
        json!({ "result": { "ok": true, "interrupted": true } }),
        json!({ "result": { "ok": false, "error": "no provider" } }),
        json!({ "error": { "code": -32603, "message": "the engine was replaced" } }),
    ] {
        let mut scene = Scene::new().await;
        scene.runs("schedule", [1, 1]).await;
        let prompt = scene.owner_asks().await;
        scene.asked_by("remote").await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(scene.h.messenger.ends(), 0, "{answer}");
        let mut reply = answer.clone();
        reply["id"] = prompt["id"].clone();
        scene.terminal.says(reply).await;
        assert_eq!(scene.told().await, 1, "{answer}");

        scene.runs("agent", [1, 1]).await;
        assert_eq!(scene.told().await, 1, "nothing is left of it: {answer}");
    }
}

/// Nobody says what became of it: the engine of the terminal was replaced, for example.
#[tokio::test(start_paused = true)]
async fn a_prompt_that_nobody_hears_of_again_holds_nothing_back_for_ever() {
    let mut scene = Scene::new().await;
    scene.runs("schedule", [1, 1]).await;
    scene.asked_by("terminal").await;
    tokio::time::sleep(Duration::from_secs(300)).await;
    assert_eq!(scene.h.messenger.ends(), 0);
    tokio::time::sleep(Duration::from_secs(310)).await;
    assert_eq!(scene.told().await, 1);

    scene.runs("terminal", [1, 1]).await;
    assert_eq!(scene.told().await, 1, "its time does not count");
}

/// A new connection to the server says nothing about the program.
#[tokio::test(start_paused = true)]
async fn a_prompt_goes_on_through_a_new_connection() {
    let mut scene = Scene::new().await;
    scene.asked_by("terminal").await;
    for state in [ConnectionState::Offline, ConnectionState::Connected] {
        scene
            .h
            .messenger
            .inject(Event::ConnectionStateChanged(state));
        settle().await;
    }
    scene.runs("terminal", [61, 1]).await;
    assert_eq!(scene.told().await, 1);
    scene.runs("terminal", [1, 1]).await;
    assert_eq!(scene.told().await, 1);
}

/// The answer of the first prompt comes when the second one already began.
#[tokio::test(start_paused = true)]
async fn a_late_failure_ends_only_its_own_prompt() {
    let mut scene = Scene::new().await;
    let first = scene.owner_asks().await;
    scene.asked_by("remote").await;
    scene.completes(false).await;
    scene.h.messenger.owner_says("and the tests");
    let second = scene.terminal.hears().await;
    let began = json!({ "origin": "remote", "text": "and the tests" });
    scene.terminal.tells("attach/prompt", began).await;
    settle().await;
    let failed = json!({ "ok": false, "error": "LLM error: no credit" });
    scene.is_done(&first, failed).await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(scene.h.messenger.ends(), 0, "the second one works");

    let text = json!({ "delta": "Done." });
    scene.terminal.tells("event/assistantText", text).await;
    scene.completes(false).await;
    scene.answers(&second).await;
    assert_eq!(scene.told().await, 1);
}

#[tokio::test(start_paused = true)]
async fn an_ordinary_agent_tells_nothing() {
    let h = Harness::started().await;
    let source = TurnSource::Engine;
    h.backend.emit(BackendEvent::TurnStarted { source });
    let interrupted = false;
    h.backend.emit(BackendEvent::TurnEnded { interrupted });
    tokio::time::sleep(A_MOMENT).await;

    assert_eq!(h.messenger.ends(), 0);

    let options = Vec::new();
    let _answer = h.backend.request(RequestKind::Question {
        question: "Which one?".into(),
        options,
        multi_select: false,
        allow_free_text: true,
    });
    h.reply_containing("Which one?").await;
    settle().await;
    assert_eq!(h.messenger.asked(), 0);
}
