//! What a person hears of their own sessions.

use push_domain::{ComputerId, ContentType, ConversationId, PushKinds, SessionKinds};
use serde_json::Value;

use super::{Env, MESSAGES, Party, message, names};

const QUESTION: &str = r#"{"tpl":"agent.approval@1","params":{"title":"Deploy v2","details":"Ship it?"},"fallback":"Deploy v2?"}"#;
const PLAN: &str = r#"{"tpl":"agent.plan@1","params":{"title":"Plan","steps":[],"state":"running"},"fallback":"Plan"}"#;

/// A device of a new web app that wants only these of the person's sessions.
fn sessions(questions: bool, finished: bool, messages: bool) -> PushKinds {
    PushKinds {
        sessions: SessionKinds::chosen(Some(questions), Some(finished), Some(messages)),
        ..PushKinds::default()
    }
}

struct Scene {
    env: Env,
    owner: Party,
    session: Party,
    chat: ConversationId,
}

impl Scene {
    async fn new() -> Self {
        let env = Env::new().await;
        env.messaging.seed_builtin_templates().await.unwrap();
        let (owner, session) = (env.user().await, env.user().await);
        let chat = env.session_of(owner, session).await;
        Self {
            env,
            owner,
            session,
            chat,
        }
    }

    async fn card(&self, body: &str) {
        let card = message(self.session, self.chat, ContentType::Rich, body);
        self.env.messaging.send_message(card).await.unwrap();
    }

    async fn finish(&self) {
        let told = self
            .env
            .messaging
            .work_finished(self.session.user, false)
            .await;
        told.unwrap();
    }

    /// The session asks in a text, because no card can hold the question.
    async fn ask_in_text(&self) {
        let asked = self.env.messaging.work_finished(self.session.user, true);
        asked.await.unwrap();
    }

    async fn is_capped(&self, kind: &str, times: u32) {
        let line = format!(
            "kind=\"{kind}\",service=\"none\",outcome=\"capped\",status=\"none\"}} {times}\n"
        );
        self.env.counted(&line).await;
    }
}

impl Env {
    /// Makes `agent` a session of `owner`, and opens the chat of the two.
    async fn session_of(&self, owner: Party, agent: Party) -> ConversationId {
        let computer = ComputerId::new();
        let enrolled = self
            .messaging
            .enroll_session_agent(owner.user, agent.user, computer);
        enrolled.await.unwrap();
        let chat = self.messaging.open_direct(owner.user, agent.user).await;
        chat.unwrap()
    }
}

#[tokio::test]
async fn each_choice_gets_its_own_kind() {
    let scene = Scene::new().await;
    let env = &scene.env;
    let mut phones = Vec::new();
    for (name, kinds) in [
        ("questions", sessions(true, false, false)),
        ("finished", sessions(false, true, false)),
        ("messages", sessions(false, false, true)),
        (
            "people",
            PushKinds {
                messages: true,
                ..sessions(false, false, false)
            },
        ),
    ] {
        let device = env.device_of(scene.owner.user).await;
        let phone = Party {
            device,
            ..scene.owner
        };
        phones.push((name, env.subscribe(phone, name, kinds).await));
    }

    scene.card(QUESTION).await;
    let asked = env.requests(2).await;
    assert_eq!(names(&asked), ["messages", "questions"]);
    env.after_the_window().await;
    env.send(scene.session, scene.chat).await;
    let written = env.requests(3).await;
    assert_eq!(names(&written[2..]), ["messages"]);
    scene.finish().await;
    let all = env.requests(4).await;
    assert_eq!(names(&all[3..]), ["finished"]);

    let (_, wants_questions) = phones.remove(0);
    let (_, wants_ends) = phones.remove(0);
    let (_, wants_all) = phones.remove(0);
    let question = wants_questions.read(&all);
    let end = wants_ends.read(&all);
    let text = wants_all.read(&all[2..]);
    assert_eq!(question["kind"], "session_question");
    assert_eq!(end["kind"], "session_finished");
    assert_eq!(text["kind"], "message");
    for notice in [&question, &end] {
        let fields: Vec<_> = notice.as_object().unwrap().keys().collect();
        assert_eq!(fields, ["expires_at", "id", "kind", "v", "who"]);
    }
}

#[tokio::test]
async fn one_chat_has_one_id_and_a_message_replaces_no_question_at_the_push_service() {
    let scene = Scene::new().await;
    let env = &scene.env;
    env.subscribe(scene.owner, "phone", sessions(true, true, true))
        .await;
    env.send(scene.session, scene.chat).await;
    env.requests(1).await;
    scene.card(QUESTION).await;
    env.requests(2).await;
    scene.finish().await;

    let requests = env.requests(3).await;

    let topics: Vec<_> = requests.iter().map(|one| one.header("topic")).collect();
    assert_ne!(topics[0], topics[1]);
    assert_eq!(topics[1], topics[2]);
}

#[tokio::test]
async fn all_notices_of_a_chat_have_the_same_id() {
    let scene = Scene::new().await;
    let env = &scene.env;
    let mut ids: Vec<Value> = Vec::new();
    for round in 0..3 {
        let phone = env
            .subscribe(scene.owner, "phone", sessions(true, true, true))
            .await;
        match round {
            0 => {
                env.send(scene.session, scene.chat).await;
            }
            1 => scene.card(QUESTION).await,
            _ => scene.finish().await,
        }
        let requests = env.requests(round + 1).await;
        ids.push(phone.read(&requests[round..])["id"].clone());
    }

    assert_eq!(ids[0], ids[1]);
    assert_eq!(ids[1], ids[2]);
}

/// Neither one waits for the other.
#[tokio::test]
async fn a_question_is_not_held_back_and_holds_nothing_back() {
    let scene = Scene::new().await;
    let env = &scene.env;
    env.subscribe(scene.owner, "phone", sessions(true, true, true))
        .await;

    scene.card(QUESTION).await;
    scene.card(QUESTION).await;
    env.requests(2).await;
    env.send(scene.session, scene.chat).await;
    env.requests(3).await;
    scene.card(QUESTION).await;
    scene.finish().await;
    env.requests(5).await;
    env.send(scene.session, scene.chat).await;

    scene.is_capped("message", 1).await;
    env.requests(5).await;
}

#[tokio::test]
async fn a_card_that_needs_no_answer_is_no_question() {
    let scene = Scene::new().await;
    let env = &scene.env;
    env.subscribe(scene.owner, "phone", sessions(true, true, false))
        .await;

    scene.card(PLAN).await;
    env.send(scene.session, scene.chat).await;
    scene.finish().await;

    env.requests(1).await;
}

/// It goes by `messages` until somebody chooses, and reads every push as a message.
#[tokio::test]
async fn an_older_web_app_gets_questions_and_ends_as_messages() {
    let scene = Scene::new().await;
    let env = &scene.env;
    let phone = env.subscribe(scene.owner, "phone", MESSAGES).await;
    env.send(scene.session, scene.chat).await;
    scene.card(QUESTION).await;
    let first = env.requests(1).await;
    assert_eq!(phone.read(&first)["kind"], "message");

    let phone = env.subscribe(scene.owner, "phone", MESSAGES).await;
    scene.finish().await;

    let all = env.requests(2).await;
    assert_eq!(phone.read(&all[1..])["kind"], "message");
    for kind in ["session_question", "session_finished"] {
        let line = format!("kind=\"{kind}\",service=\"google\",outcome=\"accepted\"");
        env.counted(&line).await;
    }
}

#[tokio::test]
async fn an_older_web_app_without_messages_gets_nothing() {
    let scene = Scene::new().await;
    let env = &scene.env;
    let calls_only = PushKinds {
        calls: true,
        missed_calls: true,
        ..PushKinds::default()
    };
    env.subscribe(scene.owner, "phone", calls_only).await;

    env.send(scene.session, scene.chat).await;
    scene.card(QUESTION).await;
    scene.finish().await;

    env.requests(0).await;
}

/// The stored owner decides, so an ordinary agent asks nobody's phone as a session does.
#[tokio::test]
async fn an_ordinary_agent_goes_by_the_messages() {
    let scene = Scene::new().await;
    let env = &scene.env;
    let agent = env.user().await;
    let enrolled = env
        .messaging
        .enroll_agent(scene.owner.user, agent.user)
        .await;
    enrolled.unwrap();
    let chat = env
        .messaging
        .open_direct(scene.owner.user, agent.user)
        .await;
    env.subscribe(scene.owner, "phone", sessions(true, true, true))
        .await;
    let laptop = Party {
        device: env.device_of(scene.owner.user).await,
        ..scene.owner
    };
    env.subscribe(laptop, "laptop", MESSAGES).await;

    let card = message(agent, chat.unwrap(), ContentType::Rich, QUESTION);
    env.messaging.send_message(card).await.unwrap();
    env.messaging
        .work_finished(agent.user, false)
        .await
        .unwrap();

    assert_eq!(names(&env.requests(1).await), ["laptop"]);
}

#[tokio::test]
async fn ends_of_work_have_limits_of_their_own() {
    let scene = Scene::new().await;
    let env = &scene.env;
    env.subscribe(scene.owner, "phone", sessions(false, true, false))
        .await;
    scene.finish().await;
    env.requests(1).await;

    scene.finish().await;
    scene.is_capped("session_finished", 1).await;
    env.requests(1).await;

    for _ in 1..60 {
        env.after_five_seconds().await;
        scene.finish().await;
    }
    env.arrived(60).await;
    env.after_five_seconds().await;
    scene.finish().await;
    scene.is_capped("session_finished", 2).await;
    env.requests(60).await;

    let other = env.user().await;
    env.session_of(scene.owner, other).await;
    env.messaging
        .work_finished(other.user, false)
        .await
        .unwrap();
    env.requests(61).await;
}

impl Env {
    /// Lets the next end of work pass the short limit. The pushes under way have asked before.
    async fn after_five_seconds(&self) {
        let mut redis = self.redis().await;
        for _ in 0..500 {
            let found: Vec<String> = redis::cmd("KEYS")
                .arg("push:finished-cap:*")
                .query_async(&mut redis)
                .await
                .unwrap();
            if !found.is_empty() {
                let deleted: redis::RedisResult<()> =
                    redis::cmd("DEL").arg(found).query_async(&mut redis).await;
                return deleted.unwrap();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("no end of work was counted");
    }
}

#[tokio::test]
async fn a_question_in_a_text_is_a_question() {
    let scene = Scene::new().await;
    let env = &scene.env;
    let phone = env
        .subscribe(scene.owner, "phone", sessions(true, false, false))
        .await;

    env.send(scene.session, scene.chat).await;
    scene.ask_in_text().await;

    assert_eq!(
        phone.read(&env.requests(1).await)["kind"],
        "session_question"
    );
    // It is no end of work, so the next one is not held back.
    env.subscribe(scene.owner, "phone", sessions(false, true, false))
        .await;
    scene.ask_in_text().await;
    scene.finish().await;
    env.requests(2).await;
}

/// The cards and the texts of a session count together.
#[tokio::test]
async fn questions_have_a_wide_limit_of_their_own() {
    let scene = Scene::new().await;
    let env = &scene.env;
    env.subscribe(scene.owner, "phone", sessions(true, true, false))
        .await;
    for _ in 0..5 {
        scene.card(QUESTION).await;
        scene.ask_in_text().await;
    }
    env.requests(10).await;

    scene.card(QUESTION).await;
    scene.is_capped("session_question", 1).await;
    scene.finish().await;
    env.requests(11).await;
    let other = env.user().await;
    env.session_of(scene.owner, other).await;
    let asked = env.messaging.work_finished(other.user, true).await;
    asked.unwrap();
    env.requests(12).await;

    for (name, count) in [("push:question-minute:*", 2), ("push:question-hour:*", 2)] {
        assert_eq!(env.keys(name).await.len(), count, "{name}");
    }
    env.delete("push:question-minute:*").await;
    let mut redis = env.redis().await;
    for key in env.keys("push:question-hour:*").await {
        let mut set = redis::cmd("SET");
        let set = set.arg(key).arg(119).arg("KEEPTTL");
        set.query_async::<()>(&mut redis).await.unwrap();
    }
    scene.card(QUESTION).await;
    env.requests(13).await;
    scene.card(QUESTION).await;
    scene.is_capped("session_question", 2).await;
    env.requests(13).await;
}

impl Env {
    async fn keys(&self, pattern: &str) -> Vec<String> {
        let mut redis = self.redis().await;
        let mut keys = redis::cmd("KEYS");
        keys.arg(pattern).query_async(&mut redis).await.unwrap()
    }

    async fn delete(&self, pattern: &str) {
        let keys = self.keys(pattern).await;
        let mut redis = self.redis().await;
        let mut delete = redis::cmd("DEL");
        let deleted = delete.arg(keys).query_async::<()>(&mut redis).await;
        deleted.unwrap();
    }
}
