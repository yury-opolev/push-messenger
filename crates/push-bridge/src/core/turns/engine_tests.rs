//! Turns and tasks while a program replaces its engine, as with `/logout` and `/login` in Coda.

use serde_json::{Value, json};

use super::work_tests::Scene;
use crate::core::tests::settle;

const OLD: Option<&str> = Some("engine-old");
const NEW: Option<&str> = Some("engine-new");

impl Scene {
    /// An event of `engine`. What the program makes itself names none.
    async fn engine(&mut self, engine: Option<&str>, event: &str, mut params: Value) {
        if let Some(engine) = engine {
            params["engineInstanceId"] = json!(engine);
        }
        self.terminal.tells(&format!("event/{event}"), params).await;
        settle().await;
    }

    async fn activity(&mut self, engine: Option<&str>, turn: &str) {
        let params = json!({ "turnId": turn, "phase": "thinking" });
        self.engine(engine, "activity", params).await;
    }

    async fn turn_ended(&mut self, engine: Option<&str>, turn: &str) {
        let params = json!({ "turnId": turn, "interrupted": false });
        self.engine(engine, "turnEnded", params).await;
    }

    async fn window(&mut self, engine: Option<&str>) {
        let params = json!({ "contextWindow": 200_000 });
        self.engine(engine, "contextWindow", params).await;
    }

    async fn text(&mut self, engine: Option<&str>, turn: &str, text: &str) {
        let params = json!({ "delta": text });
        self.engine(engine, "assistantText", params).await;
        self.activity(engine, turn).await;
        self.engine(engine, "usage", json!({})).await;
        self.engine(engine, "assistantTextComplete", json!({}))
            .await;
    }

    /// A turn of the old engine that was told.
    async fn worked_before(&mut self) {
        self.asked_by("remote").await;
        self.activity(OLD, "t-old").await;
        self.text(OLD, "t-old", "Before.").await;
        self.turn_ended(OLD, "t-old").await;
        assert_eq!(self.told().await, 1);
    }
}

/// The events of Coda 8e65cf8 in their order. Two orders waited for the `/login`. The first activity is
/// from a snapshot, so it names no engine.
#[tokio::test(start_paused = true)]
async fn the_first_turn_after_a_login_is_whole() {
    let mut scene = Scene::new().await;
    scene.worked_before().await;
    let first = scene.owner_asks().await;
    scene.h.messenger.owner_says("and this");
    let second = scene.terminal.hears().await;

    scene.asked_by("remote").await;
    scene.activity(None, "t-new").await;
    scene.window(NEW).await;
    scene.activity(NEW, "t-new").await;
    assert_eq!(scene.told().await, 1, "it works");
    scene.text(NEW, "t-new", "One.").await;
    let went_in = json!({ "messageIds": ["m-2"] });
    scene.engine(NEW, "steeringDelivered", went_in).await;
    scene.activity(NEW, "t-new").await;
    assert_eq!(scene.told().await, 1, "it still works");
    scene.text(NEW, "t-new", "Two.").await;
    scene.engine(NEW, "stop", json!({})).await;
    let complete = json!({ "interrupted": false });
    scene.engine(NEW, "turnComplete", complete).await;
    scene.turn_ended(NEW, "t-new").await;
    for prompt in [first, second] {
        scene.is_done(&prompt, json!({ "ok": true })).await;
    }
    assert_eq!(scene.told().await, 2);

    // The next `/logout`.
    let note = json!({ "text": "No provider is connected." });
    scene.terminal.tells("attach/note", note).await;
    settle().await;
    assert!(scene.says("No provider is connected."));
}

/// The program ends the turn of the lost engine itself, or its end is missing.
#[tokio::test(start_paused = true)]
async fn the_turn_of_the_lost_engine_ends_before_the_new_one() {
    for is_ended in [true, false] {
        let mut scene = Scene::new().await;
        scene.asked_by("remote").await;
        scene.activity(OLD, "t-old").await;
        if is_ended {
            scene.turn_ended(None, "t-old").await;
        }
        scene.asked_by("remote").await;
        scene.activity(None, "t-new").await;
        scene.window(NEW).await;
        scene.turn_ended(None, "t-old").await;
        assert_eq!(scene.told().await, 0, "{is_ended}: the new one runs");
        scene.text(NEW, "t-new", "Done.").await;
        scene.turn_ended(NEW, "t-new").await;

        assert_eq!(scene.told().await, 1, "{is_ended}");
    }
}

/// A late word of the old engine does not make the turn its own: the next activity says whose it is.
#[tokio::test(start_paused = true)]
async fn a_late_event_of_the_old_engine_takes_no_turn_along() {
    for names_turn in [true, false] {
        let mut scene = Scene::new().await;
        scene.worked_before().await;
        scene.asked_by("remote").await;
        scene.activity(None, "t-new").await;
        if names_turn {
            scene.turn_ended(OLD, "t-old").await;
        } else {
            scene.window(OLD).await;
        }
        scene.window(NEW).await;
        scene.activity(NEW, "t-new").await;
        assert_eq!(scene.told().await, 1, "{names_turn}: it works");
        scene.text(NEW, "t-new", "Done.").await;
        scene.turn_ended(NEW, "t-new").await;

        assert_eq!(scene.told().await, 2, "{names_turn}");
    }
}

/// From one engine to another that both have a name: nobody else ends the turn.
#[tokio::test(start_paused = true)]
async fn another_engine_ends_the_turn_of_the_one_before() {
    let mut scene = Scene::new().await;
    scene.asked_by("remote").await;
    scene.activity(OLD, "t-old").await;
    scene.window(NEW).await;

    assert_eq!(scene.told().await, 1);
}
