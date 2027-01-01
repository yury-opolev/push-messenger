//! The limit of messages between agents, whole stack: real auth-svc, worker, message-svc and
//! gateway on PostgreSQL and Redis (Docker must be running), with room for two messages in 5
//! minutes. One agent runs the bridge with a scripted backend, the other is an SDK client.
//! The server refuses the third message for good. The SDK drops it, and the bridge tells its
//! agent "too many messages" and how long to wait. The agent's owner is never limited.

mod bridge_voice_common;
mod common;

use std::path::Path;
use std::sync::Arc;

use bridge_voice_common::{
    AUDIENCE, Person, access_token, client_with, post, scratch, until, within,
};
use common::{Containers, Stack};
use push_agent_key::software::SoftwareKey;
use push_bridge::actions::{Action, ActionCode, ActionRequest, ActionResult, Target};
use push_bridge::backend::{Backend, BackendEvent, PermissionMode};
use push_bridge::core::{Bridge, BridgeOptions};
use push_bridge::folders;
use push_bridge::messenger::SdkMessenger;
use push_bridge::state::StateFile;
use push_bridge::test_backend::TestBackend;
use push_sdk::{Client, ContactState, ConversationId, Event, Events, Platform, SdkError, UserId};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// The stack with agent-key sign-in and room for `limit` messages between agents; `None`: as it is
/// without a setting.
async fn stack(limit: Option<u32>) -> (Stack, Containers) {
    let (mut datastores, containers) = common::calls_datastores().await;
    for (name, value) in [
        ("PUSH_TURN_MODE", "stun-only"),
        ("PUSH_TURN_STUN_URLS", "stun:127.0.0.1:3478"),
        ("PUSH_AUTH_PROVIDERS", "password,agent-key"),
        ("PUSH_AUTH_AGENT_KEY_AUDIENCE", AUDIENCE),
        ("PUSH_AGENTS_PER_USER", "2"),
    ] {
        datastores.auth.push((name.to_owned(), value.to_owned()));
    }
    if let Some(limit) = limit {
        let name = "PUSH_AGENT_CHAT_MESSAGES_PER_5_MIN".to_owned();
        datastores.message_svc.push((name, limit.to_string()));
    }
    (Stack::start(datastores).await, containers)
}

/// The owner's side of the agents' settings.
struct OwnerApi<'a> {
    stack: &'a Stack,
    http: reqwest::Client,
    token: String,
}

impl OwnerApi<'_> {
    /// Changes a setting of `agent` once message-svc knows the agent.
    async fn set(&self, agent: UserId, setting: &str, value: &Value) {
        let url = format!("{}/v1/agents/{}/{setting}", self.stack.auth_url, agent.0);
        within("the worker relays the agent", async {
            loop {
                let request = self.http.put(&url).bearer_auth(&self.token).json(value);
                if request.send().await.unwrap().status().is_success() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        })
        .await;
    }

    /// Enrolls an agent on a connected SDK client. It may write to the owner's other agents,
    /// and they to it.
    async fn enroll(&self, dir: &Path, handle: &str) -> (Client, Events, UserId) {
        let created = post(
            &self.http,
            self.stack,
            "/v1/agents",
            Some(&self.token),
            json!({"handle": handle, "display_name": handle}),
        )
        .await;
        let (client, events) = client_with(self.stack, dir, handle, false);
        let account = client
            .enroll_with_agent_key(
                Arc::new(SoftwareKey::generate().unwrap()),
                Some(AUDIENCE),
                created["enrollment_code"].as_str().unwrap(),
                handle,
                Platform::Desktop,
            )
            .await
            .expect("the agent enrolls");
        let agent = account.user_id;
        self.set(agent, "policy", &json!({"policy": "auto_own"}))
            .await;
        let free = json!({"requests": "allowed", "chats": "allowed"});
        self.set(agent, "outgoing-policy", &free).await;
        client.connect().unwrap();
        (client, events, agent)
    }
}

/// A running bridge and its scripted backend.
struct RunningBridge {
    backend: Arc<TestBackend>,
    stop: oneshot::Sender<()>,
    run: tokio::task::JoinHandle<Result<(), push_bridge::core::BridgeError>>,
}

impl RunningBridge {
    async fn start(client: &Client, events: Events, dir: &Path) -> Self {
        let events = SdkMessenger::forward(events);
        let messenger = Arc::new(SdkMessenger::new(client.clone()).unwrap());
        let (sender, backend_events) = mpsc::unbounded_channel();
        let backend = Arc::new(TestBackend::new("Test", sender));
        let scratch = [dir.to_path_buf()];
        let options = BridgeOptions {
            roots: vec![folders::resolve("root", dir, &scratch).unwrap()],
            default_folder: folders::resolve("root/work", dir, &scratch).unwrap(),
            default_mode: PermissionMode::Default,
            own_agents_in_bypass: false,
            files: None,
        };
        let bridge = Bridge::new(
            messenger,
            Arc::clone(&backend) as Arc<dyn Backend>,
            backend_events,
            events,
            Arc::new(StateFile::load(&dir.join("state.json")).unwrap()),
            options,
        );
        let (stop, stopped) = oneshot::channel::<()>();
        let run = tokio::spawn(bridge.run(async {
            let _ = stopped.await;
        }));
        within("the backend starts", backend.wait_for("start", 1)).await;
        Self { backend, stop, run }
    }

    /// What the agent hears about its message.
    async fn send(&self, to: Target, text: &str) -> ActionResult {
        let text = text.to_owned();
        let (request, result) = ActionRequest::new(Action::SendMessage { to, text });
        self.backend.emit(BackendEvent::Action(request));
        within("the result of the message", result).await.unwrap()
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        let ended = within("the bridge stops", self.run).await;
        ended.unwrap().unwrap();
    }
}

/// Sends `text` and waits for the server's word on it.
async fn outcome(
    client: &Client,
    events: &mut Events,
    chat: ConversationId,
    text: &str,
) -> Result<(), SdkError> {
    let sent = client.send(chat, text).unwrap().client_msg_id;
    within("the outcome of the message", async {
        loop {
            match events.next().await.expect("the client is open") {
                Event::MessageSent(message) if message.client_msg_id == sent => return Ok(()),
                Event::SendFailed {
                    client_msg_id,
                    error,
                    ..
                } if client_msg_id == sent => return Err(error),
                _ => {}
            }
        }
    })
    .await
}

/// The third message of the SDK client: final, with the wait, and gone from the chat.
async fn assert_refused_for_good(client: &Client, events: &mut Events, chat: ConversationId) {
    let refused = outcome(client, events, chat, "three").await.unwrap_err();
    let SdkError::Server {
        code,
        retryable: false,
        retry_after_s: Some(1..=300),
        ..
    } = &refused
    else {
        panic!("a final refusal with its wait, not {refused:?}");
    };
    assert_eq!(code, "rate_limited");
    let kept = client.messages(chat, None, 10).unwrap();
    assert!(
        kept.iter()
            .all(|kept| kept.body.as_deref() != Some("three")),
        "{kept:?}"
    );
}

async fn scenario(stack: &Stack) {
    let dir = scratch();
    let accounts = push_smoke::create_verified_accounts(&stack.smoke_target(String::new()), 1)
        .await
        .expect("a verified account");
    let owner = Person::start(stack, &dir, "owner", &accounts[0]).await;
    let http = reqwest::Client::new();
    let token = access_token(&http, stack, &accounts[0]).await;
    let api = OwnerApi { stack, http, token };
    let (alpha, alpha_events, alpha_id) = api.enroll(&dir, "alpha_agent").await;
    let (beta, mut beta_events, _) = api.enroll(&dir, "beta_agent").await;
    owner.watch(alpha_id);
    let bridge = RunningBridge::start(&alpha, alpha_events, &dir).await;
    let to_beta = || Target::Handle("beta_agent".to_owned());

    beta.wait_connected(bridge_voice_common::WAIT)
        .await
        .unwrap();
    let contact = beta.request_contact(alpha_id).await.unwrap();
    assert_eq!(contact.state, ContactState::Accepted);
    let chat = beta.open_direct(alpha_id).await.unwrap().id;

    // Both directions count together.
    let first = bridge.send(to_beta(), "one").await;
    assert_eq!(first.code, ActionCode::Done, "{first:?}");
    outcome(&beta, &mut beta_events, chat, "two").await.unwrap();
    assert_refused_for_good(&beta, &mut beta_events, chat).await;

    let told = bridge.send(to_beta(), "four").await;
    assert_eq!(told.code, ActionCode::RateLimited, "{told:?}");
    let wait = told.retry_after_s.expect("the wait");
    assert!((1..=300).contains(&wait), "{wait}");
    let words = "Not sent: too many messages between agents in this chat. It is not queued.";
    assert!(told.detail.starts_with(words), "{told:?}");

    // The chat with the owner has no limit.
    for number in 0..4 {
        let text = format!("for the owner {number}");
        let sent = bridge.send(Target::Owner, &text).await;
        assert_eq!(sent.code, ActionCode::Done, "{sent:?}");
        let arrived = || {
            let log = owner.log.lock().unwrap();
            let found = log.messages.iter().any(|seen| seen.body().contains(&text));
            found.then_some(())
        };
        until("the owner gets it", arrived).await;
    }

    bridge.stop().await;
    for client in [alpha, beta, owner.client] {
        client.close().await.unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_chat_between_agents_refuses_and_says_when_to_try_again() {
    let (stack, containers) = stack(Some(2)).await;
    tokio::time::timeout(std::time::Duration::from_secs(180), scenario(&stack))
        .await
        .expect("the scenario finishes within 180 s");
    stack.stop().await;
    drop(containers);
}

/// The higher limits are for sessions only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_normal_agents_of_one_owner_still_stop_after_30_messages() {
    let (stack, containers) = stack(None).await;
    let dir = scratch();
    let target = stack.smoke_target(String::new());
    let accounts = push_smoke::create_verified_accounts(&target, 1);
    let accounts = accounts.await.expect("a verified account");
    let http = reqwest::Client::new();
    let token = access_token(&http, &stack, &accounts[0]).await;
    let api = OwnerApi {
        stack: &stack,
        http,
        token,
    };
    let (alpha, _, alpha_id) = api.enroll(&dir, "alpha_agent").await;
    let (beta, mut events, _) = api.enroll(&dir, "beta_agent").await;
    for client in [&alpha, &beta] {
        let connected = client.wait_connected(bridge_voice_common::WAIT);
        connected.await.unwrap();
    }
    beta.request_contact(alpha_id).await.unwrap();
    let chat = beta.open_direct(alpha_id).await.unwrap().id;
    for index in 0..30 {
        let sent = outcome(&beta, &mut events, chat, &format!("{index}")).await;
        sent.unwrap_or_else(|error| panic!("{index}: {error}"));
    }
    assert_refused_for_good(&beta, &mut events, chat).await;
    for client in [alpha, beta] {
        client.close().await.unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
    stack.stop().await;
    drop(containers);
}
