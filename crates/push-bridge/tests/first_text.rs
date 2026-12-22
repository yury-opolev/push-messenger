//! A contact's first text in a new direct chat, over the real client: the text comes
//! before the client knows what kind of chat it is in.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use push_bridge::backend::PermissionMode;
use push_bridge::config::EchoConfig;
use push_bridge::core::{Bridge, BridgeOptions};
use push_bridge::echo::EchoBackend;
use push_bridge::forward::forward;
use push_bridge::messenger::{EVENT_QUEUE, SdkMessenger, param};
use push_bridge::state::StateFile;
use push_sdk::testing::{AgentServer, FakeAuth};
use push_sdk::{Client, Config, ConversationId, Events, MemorySecretStore, Platform, UserId};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Long enough for the bridge to look at a text before the listing is answered.
const LATE: Duration = Duration::from_millis(400);
/// Longer than any test runs.
const FOR_EVER: Duration = Duration::from_secs(3_600);
/// How long a question waits for the connection, and then for its answer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// The agent's server and what the agent keeps on its machine.
struct World {
    auth: FakeAuth,
    server: AgentServer,
    secrets: Arc<MemorySecretStore>,
    folder: PathBuf,
}

/// The bridge process: its client and its loop.
struct Process {
    client: Client,
    bridge: JoinHandle<()>,
}

impl World {
    async fn new() -> Self {
        let auth = FakeAuth::start().await;
        let server = AgentServer::start(auth.identity.clone()).await;
        let folder = std::env::temp_dir().join(format!("push-first-text-{}", UserId::new()));
        std::fs::create_dir_all(&folder).unwrap();
        Self {
            auth,
            server,
            secrets: Arc::new(MemorySecretStore::new()),
            folder,
        }
    }

    /// What the bridge remembers.
    fn state(&self) -> Arc<StateFile> {
        Arc::new(StateFile::load(&self.folder.join("state.json")).unwrap())
    }

    /// The agent's client, signed in and not connected.
    async fn client(&self) -> (Client, Events) {
        // As the bridge opens it: a new run knows nothing of the messages before.
        let config = Config {
            request_timeout: REQUEST_TIMEOUT,
            ..Config::new(&self.auth.url, &self.server.url, ":memory:")
        };
        let (client, events) = Client::open(config, self.secrets.clone()).unwrap();
        client
            .sign_in("agent@example.com", "password", "bridge", Platform::Desktop)
            .await
            .unwrap();
        (client, events)
    }

    /// Starts the bridge with the echo agent, as `push-agent-bridge run` does.
    async fn start(&self) -> Process {
        let (client, events) = self.client().await;
        let state = self.state();
        let target = forward(events);
        let (listener, messenger_events) = mpsc::channel(EVENT_QUEUE);
        *target.lock().unwrap() = listener;
        client.connect().unwrap();
        let (sender, backend_events) = mpsc::unbounded_channel();
        let bridge = Bridge::new(
            Arc::new(SdkMessenger::new(client.clone()).unwrap()),
            Arc::new(EchoBackend::new(EchoConfig::default(), sender)),
            backend_events,
            messenger_events,
            state,
            BridgeOptions {
                roots: vec![self.folder.clone()],
                default_folder: self.folder.clone(),
                default_mode: PermissionMode::Default,
                loop_guard_turns: None,
            },
        );
        let bridge = tokio::spawn(async move {
            let _ = bridge.run(std::future::pending()).await;
        });
        client
            .wait_connected(Duration::from_secs(10))
            .await
            .unwrap();
        tokio::time::sleep(LATE).await;
        Process { client, bridge }
    }

    /// The agent's echoes in `conversation`, without the notice.
    fn echoes(&self, conversation: ConversationId) -> Vec<String> {
        let bodies = self.server.sent_in(conversation);
        let texts = bodies.iter().filter_map(|body| param(body, "text"));
        texts.filter(|text| text.starts_with("echo: ")).collect()
    }

    /// Waits for `count` echoes, then a little longer for one too many.
    async fn echoed(&self, conversation: ConversationId, count: usize) -> Vec<String> {
        for _ in 0..100 {
            if self.echoes(conversation).len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(2 * LATE).await;
        self.echoes(conversation)
    }

    /// A new contact, whom the agent just heard of.
    async fn contact(&self) -> UserId {
        let contact = UserId::new();
        self.server.accept_contact(contact);
        tokio::time::sleep(LATE).await;
        contact
    }
}

impl Process {
    /// Ends at once, as a killed bridge does.
    async fn stop(self) {
        self.bridge.abort();
        let _ = self.bridge.await;
        self.client.close().await.unwrap();
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// `sender` writes the first text of `chat`, and the agent holds it while the server has
/// its question for the kind.
async fn first_text(world: &World, chat: ConversationId, sender: UserId) {
    world.server.delay_listings(FOR_EVER);
    let before = world.server.listings();
    world.server.write(chat, sender, "one");
    // The client asks when it stores the text, and the bridge when it looks at it.
    until("both questions", || world.server.listings() >= before + 2).await;
    assert!(world.server.sent_in(chat).is_empty());
}

#[tokio::test]
async fn the_first_text_in_a_new_direct_chat_is_answered_once() {
    let world = World::new().await;
    let process = world.start().await;
    let alice = world.contact().await;
    let chat = world.server.new_direct(alice);
    first_text(&world, chat, alice).await;
    world.server.write(chat, alice, "two");
    world.server.delay_listings(Duration::ZERO);
    assert_eq!(world.echoed(chat, 2).await, ["echo: one", "echo: two"]);
    process.stop().await;
}

#[tokio::test]
async fn the_first_text_in_a_new_group_is_never_answered() {
    let world = World::new().await;
    let process = world.start().await;
    let alice = world.contact().await;
    let group = world.server.new_group(alice);
    first_text(&world, group, alice).await;
    world.server.delay_listings(Duration::ZERO);
    // The direct chat of the same person works, and then the group was looked at too.
    let chat = world.server.new_direct(alice);
    world.server.write(chat, alice, "one");
    assert_eq!(world.echoed(chat, 1).await, ["echo: one"]);
    tokio::time::sleep(REQUEST_TIMEOUT + LATE).await;
    assert!(world.server.sent_in(group).is_empty());
    process.stop().await;
}

#[tokio::test]
async fn the_first_text_is_answered_once_the_server_is_back() {
    let world = World::new().await;
    let process = world.start().await;
    let alice = world.contact().await;
    let chat = world.server.new_direct(alice);
    first_text(&world, chat, alice).await;
    world.server.go_away();
    // Longer than one question waits for a connection.
    tokio::time::sleep(REQUEST_TIMEOUT + LATE).await;
    assert!(world.echoes(chat).is_empty());
    world.server.delay_listings(Duration::ZERO);
    world.server.come_back();
    assert_eq!(world.echoed(chat, 1).await, ["echo: one"]);
    process.stop().await;
}

#[tokio::test]
async fn the_first_text_is_answered_by_the_next_run_when_the_bridge_ends_too_soon() {
    let world = World::new().await;
    let process = world.start().await;
    let alice = world.contact().await;
    let chat = world.server.new_direct(alice);
    first_text(&world, chat, alice).await;
    let is_noted = || !world.state().get().unhandled.waiting.is_empty();
    until("the note for the next run", is_noted).await;
    process.stop().await;
    world.server.delay_listings(Duration::ZERO);

    let process = world.start().await;
    assert_eq!(world.echoed(chat, 1).await, ["echo: one"]);
    process.stop().await;

    // Answered now: a third run leaves it alone.
    let process = world.start().await;
    assert_eq!(world.echoed(chat, 2).await, ["echo: one"]);
    process.stop().await;
}

/// Waits until `done` holds.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}
