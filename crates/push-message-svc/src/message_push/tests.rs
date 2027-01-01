mod failures;
mod recipients;
mod sessions;

use std::ops::Deref;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use push_domain::{ClientMsgId, ContentType, ConversationId, SendMessage, SendReceipt};
use serde_json::json;

use super::testing::{MESSAGES, new_message, push_on};
use super::{MessageListener, NoticeId};
use crate::notify::RedisNotifier;
use crate::web_push::encrypt::MAX_MESSAGE_BYTES;
use crate::web_push::testing::server::{Received, Reply};
use crate::web_push::testing::world::{CREATED, Ground, Party, World, name_of};
use crate::web_push::who::who;

/// The service as it runs: its core tells the notifier, and the notifier tells the pushes.
struct Env(World<RedisNotifier>);

impl Deref for Env {
    type Target = World<RedisNotifier>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Env {
    async fn new() -> Self {
        Self::with(|_| CREATED).await
    }

    /// `reply` decides by the name of the endpoint.
    async fn with(reply: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let ground = Ground::new(reply).await;
        let url = ground.database.url();
        Self::over(ground, &url).await
    }

    /// The limit is kept in the Redis at `limit_url`.
    async fn over(ground: Ground, limit_url: &str) -> Self {
        let notifier = RedisNotifier::connect(&ground.database.url())
            .await
            .unwrap();
        let push = push_on(&ground, limit_url).await;
        Self(ground.with_people(notifier.with_messages(Arc::new(push))))
    }

    /// Two people in a direct chat.
    async fn chat(&self) -> (Party, Party, ConversationId) {
        let (alice, bob) = self.friends().await;
        let chat = self.messaging.open_direct(alice.user, bob.user).await;
        (alice, bob, chat.unwrap())
    }

    async fn send(&self, from: Party, chat: ConversationId) -> SendReceipt {
        let command = message(from, chat, ContentType::Text, "a secret text");
        self.messaging.send_message(command).await.unwrap()
    }

    /// Lets the next message make a push again, as after 30 seconds.
    async fn after_the_window(&self) {
        let mut redis = self.redis().await;
        let done: redis::RedisResult<()> = redis::cmd("FLUSHDB").query_async(&mut redis).await;
        done.unwrap();
    }

    async fn is_capped(&self, times: u32) {
        let line = format!(
            "kind=\"message\",service=\"none\",outcome=\"capped\",status=\"none\"}} {times}\n"
        );
        self.counted(&line).await;
    }
}

fn message(from: Party, chat: ConversationId, kind: ContentType, body: &str) -> SendMessage {
    SendMessage {
        sender: from.user,
        device: from.device,
        conversation: chat,
        client_msg_id: ClientMsgId::new(),
        content_type: kind,
        body: body.as_bytes().to_vec(),
        client_ts: None,
        attachments: Vec::new(),
        files_allowed: false,
        correlation: None,
        approvals_off: None,
    }
}

fn names(requests: &[Received]) -> Vec<&str> {
    let mut names: Vec<_> = requests.iter().map(name_of).collect();
    names.sort_unstable();
    names
}

#[tokio::test]
async fn a_push_holds_these_fields_and_nothing_private() {
    let env = Env::new().await;
    let (alice, bob, chat) = env.chat().await;
    let phone = env.subscribe(bob, "phone", MESSAGES).await;
    let key = phone.who_key;

    let sent = env.send(alice, chat).await;

    let requests = env.requests(1).await;
    let expires_at: DateTime<Utc> = sent.server_ts + TimeDelta::hours(24);
    let id = serde_json::from_slice::<serde_json::Value>(
        &NoticeId::new(&key, chat).notice("message", "", 0),
    );
    assert_eq!(
        phone.read(&requests),
        json!({
            "v": 1,
            "kind": "message",
            "id": id.unwrap()["id"],
            "who": who(&key, alice.user),
            "expires_at": expires_at.timestamp_millis(),
        })
    );
    let request = &requests[0];
    assert_eq!(request.body.len(), 86 + MAX_MESSAGE_BYTES + 1 + 16);
    assert_eq!(request.header("urgency"), "normal");
    let ttl: u32 = request.header("ttl").parse().unwrap();
    assert!((86_390..=86_400).contains(&ttl), "{ttl}");
    let head = format!("{} {:?}", request.line, request.headers);
    for private in [chat.0, alice.user.0, bob.user.0, bob.device.0] {
        assert!(!head.contains(&private.to_string()));
        assert!(!env.metrics.render(None).contains(&private.to_string()));
    }
}

#[tokio::test]
async fn a_conversation_has_one_id_on_each_device() {
    let env = Env::new().await;
    let (alice, bob, chat) = env.chat().await;
    let laptop = Party {
        device: env.device_of(bob.user).await,
        ..bob
    };
    let on_phone = env.subscribe(bob, "phone", MESSAGES).await;
    let on_laptop = env.subscribe(laptop, "laptop", MESSAGES).await;

    env.send(alice, chat).await;
    let first = env.requests(2).await;
    env.after_the_window().await;
    env.send(alice, chat).await;
    let all = env.requests(4).await;

    let topics = |name| -> Vec<&str> {
        let mine = all.iter().filter(|request| name_of(request) == name);
        mine.map(|request| request.header("topic")).collect()
    };
    let (phone, laptop) = (topics("phone"), topics("laptop"));
    assert_eq!(phone[0], phone[1]);
    assert_eq!(laptop[0], laptop[1]);
    assert_ne!(phone[0], laptop[0]);
    let (phone_news, laptop_news) = (on_phone.read(&first), on_laptop.read(&first));
    assert_ne!(phone_news["id"], laptop_news["id"]);
    assert_ne!(phone_news["who"], laptop_news["who"]);
    assert_ne!(phone[0], phone_news["id"]);
}

#[tokio::test]
async fn a_second_message_within_30_seconds_makes_no_push() {
    let env = Env::new().await;
    let (alice, bob, chat) = env.chat().await;
    env.subscribe(bob, "phone", MESSAGES).await;
    env.send(alice, chat).await;
    env.requests(1).await;

    env.send(alice, chat).await;
    env.is_capped(1).await;
    env.requests(1).await;

    let mut redis = env.redis().await;
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg("push:message-cap:*")
        .query_async(&mut redis)
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    assert!(!keys[0].contains(&chat.0.to_string()));
    let ttl: i64 = redis::cmd("TTL")
        .arg(&keys[0])
        .query_async(&mut redis)
        .await
        .unwrap();
    assert!((1..=30).contains(&ttl), "{ttl}");
}

#[tokio::test]
async fn another_conversation_has_a_limit_of_its_own() {
    let env = Env::new().await;
    let (alice, bob, chat) = env.chat().await;
    env.subscribe(bob, "phone", MESSAGES).await;
    let group = env
        .messaging
        .create_group(alice.user, "Group", &[bob.user])
        .await
        .unwrap();

    env.send(alice, chat).await;
    env.send(alice, group).await;

    env.requests(2).await;
}

#[tokio::test]
async fn two_replicas_make_one_push() {
    let env = Env::new().await;
    let (alice, bob, _) = env.chat().await;
    env.subscribe(bob, "phone", MESSAGES).await;
    let url = env.database.url();
    let (one, other) = (push_on(&env, &url).await, push_on(&env, &url).await);
    let message = new_message(alice.user, bob.user);

    one.stored(message.clone());
    other.stored(message);

    env.is_capped(1).await;
    env.requests(1).await;
}
