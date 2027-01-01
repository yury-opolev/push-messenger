//! Work that a session hands over to another one, with the times of a slow model.

use std::time::Duration;

use serde_json::json;

use super::work_tests::Scene;
use crate::actions::ActionCode;
use crate::core::attach_tests::{act, message, session};
use crate::core::own_agents::tests::add_own_agent;
use crate::core::tests::settle;

async fn pass(seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
}

impl Scene {
    async fn with_partner() -> Self {
        let scene = Self::new().await;
        let beta = scene.h.messenger.add_session("s-beta", "Beta");
        let beta = push_sdk::OtherSession {
            handle: Some("s-beta".into()),
            ..session(beta, Some(true))
        };
        scene.h.messenger.set_sessions(vec![beta]);
        scene
    }

    /// The model writes to the other session.
    async fn hands_over(&self) {
        let sent = act(&self.h, message("@s-beta")).await;
        assert_eq!(sent.code, ActionCode::Done, "{sent:?}");
        settle().await;
    }

    /// A turn whose first output takes `silent` seconds and that writes to the other session.
    async fn orders(&mut self, origin: &str, silent: u64) {
        self.asked_by(origin).await;
        pass(silent).await;
        self.writes("I ask Beta.").await;
        self.hands_over().await;
        self.completes(false).await;
    }

    fn pushes(&self) -> usize {
        self.h.messenger.ends()
    }
}

#[tokio::test(start_paused = true)]
async fn joint_work_is_told_once_after_two_quiet_minutes() {
    // The hand-over, the gaps until an answer, and the answers' turns.
    for (hand_over, gaps) in [(10, [20, 20, 20]), (64, [40, 30, 20]), (20, [20, 40, 110])] {
        let mut scene = Scene::with_partner().await;
        scene.orders("remote", hand_over).await;
        for gap in gaps {
            pass(gap).await;
            assert_eq!(scene.pushes(), 0, "{hand_over}, {gap}");
            scene.runs("agent", [20, 2]).await;
        }
        pass(115).await;
        assert_eq!(scene.pushes(), 0, "{hand_over}: two minutes are not over");

        pass(10).await;
        assert_eq!(scene.pushes(), 1, "{hand_over}");
        scene.runs("agent", [20, 2]).await;
        pass(300).await;
        assert_eq!(scene.pushes(), 1, "a late answer");
    }
}

#[tokio::test(start_paused = true)]
async fn work_that_is_not_handed_over_to_a_session_is_told_at_once() {
    let mut scene = Scene::with_partner().await;
    add_own_agent(&scene.h.messenger, "helper");
    scene.asked_by("remote").await;
    scene.writes("I ask the helper.").await;
    let sent = act(&scene.h, message("@helper")).await;
    assert_eq!(sent.code, ActionCode::Done, "{sent:?}");
    scene.completes(false).await;

    assert_eq!(scene.told().await, 1);
    // What was told has no part in the next work.
    scene.orders("remote", 1).await;
    pass(130).await;
    scene.runs("remote", [1, 1]).await;
    assert_eq!(scene.told().await, 3);
}

#[tokio::test(start_paused = true)]
async fn an_answer_to_another_session_is_told_to_nobody() {
    let mut scene = Scene::with_partner().await;
    scene.orders("agent", 20).await;
    pass(300).await;
    assert_eq!(scene.pushes(), 0);

    scene.runs("remote", [1, 1]).await;
    assert_eq!(scene.told().await, 1, "the next work is no joint work");
}

#[tokio::test(start_paused = true)]
async fn a_new_order_joins_the_joint_work() {
    let mut scene = Scene::with_partner().await;
    scene.orders("remote", 10).await;
    pass(100).await;
    scene.runs("remote", [1, 1]).await;
    pass(100).await;
    assert_eq!(scene.pushes(), 0);

    pass(25).await;
    assert_eq!(scene.pushes(), 1);
    pass(300).await;
    assert_eq!(scene.pushes(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_wait_without_a_word() {
    for is_in_a_turn in [true, false] {
        let mut scene = Scene::with_partner().await;
        scene.orders("remote", 10).await;
        pass(30).await;
        if is_in_a_turn {
            scene.asked_by("agent").await;
            scene.writes("I read it.").await;
        }
        scene.stops(json!({ "ok": true })).await;
        if is_in_a_turn {
            scene.completes(true).await;
        }
        pass(300).await;

        assert_eq!(scene.pushes(), 0, "{is_in_a_turn}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_task_and_a_question_hold_the_two_minutes_back() {
    let mut scene = Scene::with_partner().await;
    scene.asked_by("remote").await;
    scene.writes("I build it and ask Beta.").await;
    scene.task("event/taskStarted", "build").await;
    scene.hands_over().await;
    scene.completes(false).await;
    pass(600).await;
    assert_eq!(scene.pushes(), 0, "the task runs");
    scene.task("event/taskCompleted", "build").await;
    pass(60).await;

    scene.terminal.asks(json!("r-1")).await;
    scene.h.card(1).await;
    pass(600).await;
    assert_eq!(scene.pushes(), 0, "the question is open");
    let gone = json!({ "id": "r-1" });
    scene.terminal.tells("attach/requestResolved", gone).await;
    pass(115).await;
    assert_eq!(scene.pushes(), 0);
    pass(10).await;
    assert_eq!(scene.pushes(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_failed_leaves_the_end_of_joint_work() {
    let mut scene = Scene::with_partner().await;
    scene.orders("remote", 10).await;
    pass(20).await;
    scene.stop_fails().await;
    pass(125).await;

    assert_eq!(scene.pushes(), 1);
}

/// Such as a server: it hides the end for half an hour after its start, whatever comes meanwhile.
#[tokio::test(start_paused = true)]
async fn a_task_that_never_ends_holds_the_end_back_for_half_an_hour() {
    let mut scene = Scene::with_partner().await;
    scene.asked_by("remote").await;
    scene.writes("I start the server and ask Beta.").await;
    scene.task("event/taskStarted", "server").await;
    scene.hands_over().await;
    scene.completes(false).await;
    pass(20 * 60).await;
    scene.task("event/taskStarted", "server").await;
    scene.orders("remote", 10).await;
    pass(9 * 60).await;
    assert_eq!(scene.pushes(), 0, "29 minutes");
    pass(2 * 60).await;
    assert_eq!(scene.pushes(), 1, "31 minutes");
    pass(3600).await;
    assert_eq!(scene.pushes(), 1);

    scene.runs("remote", [1, 1]).await;
    assert_eq!(scene.told().await, 2, "work alone");
    scene.orders("remote", 10).await;
    pass(115).await;
    assert_eq!(scene.pushes(), 2);
    pass(10).await;
    assert_eq!(scene.pushes(), 3, "the server holds nothing back any more");

    // A task that starts later does.
    scene.asked_by("remote").await;
    scene.writes("I build it and ask Beta.").await;
    scene.task("event/taskStarted", "build").await;
    scene.hands_over().await;
    scene.completes(false).await;
    pass(10 * 60).await;
    assert_eq!(scene.pushes(), 3);
    scene.task("event/taskCompleted", "build").await;
    pass(125).await;
    assert_eq!(scene.pushes(), 4);
}

/// Each event of the engine names it. A new one has none of the tasks of the old one.
#[tokio::test(start_paused = true)]
async fn the_tasks_of_an_engine_that_is_gone_hold_nothing_back() {
    let mut scene = Scene::with_partner().await;
    let of = |engine: &str, mut params: serde_json::Value| {
        params["engineInstanceId"] = json!(engine);
        params
    };
    scene.asked_by("remote").await;
    scene.writes("I build it and ask Beta.").await;
    let task = json!({ "taskId": "1", "description": "build", "mode": "background" });
    let task = of("one", task);
    scene.terminal.tells("event/taskStarted", task).await;
    settle().await;
    scene.hands_over().await;

    // The turn of the old engine ended with it.
    scene.asked_by("agent").await;
    let text = of("two", json!({ "delta": "Version 2." }));
    scene.terminal.tells("event/assistantText", text).await;
    let complete = of("two", json!({ "interrupted": false }));
    scene.terminal.tells("event/turnComplete", complete).await;
    settle().await;
    pass(125).await;

    assert_eq!(scene.pushes(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_minute_of_the_terminal_counts_for_the_whole_joint_work() {
    for (gap, told) in [(40, 1), (5, 0)] {
        let mut scene = Scene::with_partner().await;
        scene.orders("terminal", 10).await;
        pass(gap).await;
        scene.runs("agent", [20, 1]).await;
        pass(300).await;

        assert_eq!(scene.pushes(), told, "{gap}");
    }
}
