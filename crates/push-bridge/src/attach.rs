//! `attach`: the agent of one session that runs in another program (docs/agent-bridge.md,
//! "Attach to a session"). The program started this bridge; when it closes the pipes, the
//! bridge goes offline and ends.

use std::io;
use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use push_sdk::{
    Client, Config, ConnectionState, ConversationId, Event, Events, MemorySecretStore, Platform,
    SdkError, SessionSignIn, UserId,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Mutex, mpsc, watch};
use tokio::time::Instant;

use crate::coda::backend::attach::{AttachBackend, Attachment, LAST_WORDS, Progress};
use crate::computer::{Computer, Problem, Record};
use crate::config::{KeyStorage, computer_name, socket_url_of};
use crate::core::{Bridge, BridgeOptions};
use crate::files::config::FilesConfig;
use crate::forward::{EventSource, forward};
use crate::messenger::{EVENT_QUEUE, Messenger, SdkMessenger};
use crate::state::{self, State, StateFile};
use crate::tools::serving::{Tools, serve_tools};

mod titles;

/// The first and the longest wait before another try.
const FIRST_WAIT: Duration = Duration::from_secs(2);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// Two sign-ins are at least this far apart.
pub const SIGN_IN_GAP: Duration = Duration::from_secs(30);
/// The server lets the place of a lost connection go within 90 seconds.
const IN_USE_TRIES: usize = 5;
/// At the end: how often, and how long apart, to look whether everything was sent.
const LAST_LOOKS: usize = 30;
const LOOK: Duration = Duration::from_millis(100);
/// What the program said last still goes out for this long after it is gone.
const DRAIN: Duration = Duration::from_secs(1);
/// How long signing out may take at the end. The program is gone by then, so the server
/// removes a device that stays by itself.
const SIGN_OUT_WAIT: Duration = Duration::from_secs(5);

/// The code for the program when the session cannot be served. The program has it already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

/// Where the bridge connects to.
pub struct Server<'a> {
    pub computer: &'a Computer,
    /// The gateway's socket when it is not at the server's own address.
    pub socket_url: Option<String>,
    /// [`SIGN_IN_GAP`]; shorter in tests.
    pub sign_in_gap: Duration,
}

/// The command `attach --server <server>`: greets the program at the other end of `pipes` and
/// serves its session. `log` opens the log in a folder. The error is a sentence for a person.
pub async fn run<R, W>(
    (reader, writer): (R, W),
    (dir, server): (&Path, &str),
    log: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), String>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let computer = Computer::new(server, dir, KeyStorage::Windows)
        .map_err(|_| "the server's address is not usable")?;
    let attachment = Attachment::accept(reader, writer).await;
    let attachment = attachment.map_err(|error| error.to_string())?;
    let folder = computer.session_dir(&attachment.hello.session_ref);
    log(&folder).map_err(|error| format!("the log cannot be opened: {error}"))?;
    let server = Server {
        computer: &computer,
        socket_url: None,
        sign_in_gap: SIGN_IN_GAP,
    };
    let result = serve(&attachment, &server).await;
    let _ = tokio::time::timeout(LAST_WORDS, attachment.closed()).await;
    result.map_err(|Refused(code)| format!("attach ended ({code})"))
}

/// Serves the session of `attachment` until its program is gone. Tells the program each
/// change of the connection, and at the end why it could not go on.
pub async fn serve(attachment: &Attachment, server: &Server<'_>) -> Result<(), Refused> {
    attachment.tell_state("connecting", None);
    let result = match Attached::open(attachment, server) {
        Ok(attached) => attached.run().await,
        Err(refused) => Err(refused),
    };
    match &result {
        Ok(()) => tracing::info!(event = "attach_ended"),
        Err(Refused(code)) => {
            tracing::warn!(event = "attach_refused", code = code.as_str());
            attachment.tell_state("failed", Some(code));
        }
    }
    result
}

struct Attached<'a> {
    attachment: &'a Attachment,
    client: Client,
    target: Arc<std::sync::Mutex<mpsc::Sender<Event>>>,
    account: Mutex<Keeper<'a>>,
    state: Arc<StateFile>,
    options: BridgeOptions,
    tools: Option<Tools>,
    progress: Arc<Progress>,
    is_online: watch::Receiver<bool>,
}

impl<'a> Attached<'a> {
    fn open(attachment: &'a Attachment, server: &Server<'_>) -> Result<Self, Refused> {
        let computer = server.computer;
        let record = computer.record().ok_or_else(|| refused("not_connected"))?;
        let hello = &attachment.hello;
        let dir = computer.session_dir(&hello.session_ref);
        let state = StateFile::load(&dir.join(state::FILE_NAME)).map_err(|_| refused("failed"))?;
        let state = Arc::new(state);
        let (client, events) = open_client(server).map_err(|_| refused("failed"))?;
        let sender = client.clone();
        let is_sent = Box::new(move || !sender.has_unsent().unwrap_or(true));
        let progress = Progress::new(Arc::clone(&state), is_sent);
        let (online, is_online) = watch::channel(false);
        let (losses, lost) = mpsc::unbounded_channel();
        let target = forward(Told {
            events,
            attachment: attachment.clone(),
            online,
            losses,
        });
        Ok(Self {
            attachment,
            target,
            account: Mutex::new(Keeper {
                attachment,
                client: client.clone(),
                sign_in: sign_in(computer, &record, attachment)?,
                lost,
                gap: server.sign_in_gap,
                signed_in_at: None,
                state: Arc::clone(&state),
                agent: None,
                was_online: is_online.clone(),
                place_tries: None,
            }),
            client,
            state,
            progress,
            options: options(&hello.folder, &dir, attachment),
            tools: serve_tools(&dir),
            is_online,
        })
    }

    async fn run(self) -> Result<(), Refused> {
        let result = tokio::select! {
            result = self.serve() => result,
            () = self.progress.keep() => Ok(()),
            () = self.keep_name() => Ok(()),
        };
        if let Some(tools) = &self.tools {
            tools.serving.abort();
        }
        self.leave().await;
        result
    }

    async fn keep_name(&self) {
        let rename = |name: String| {
            let client = self.client.clone();
            async move { client.update_profile(Some(&name), None).await.map(drop) }
        };
        titles::keep_name(self.attachment.titles(), self.is_online.clone(), rename).await;
    }

    /// What is still queued goes out, and then the device goes: without that, a few restarts
    /// would fill the session's devices.
    async fn leave(self) {
        for _ in 0..LAST_LOOKS {
            if !self.client.has_unsent().unwrap_or(false) || !*self.is_online.borrow() {
                break;
            }
            tokio::time::sleep(LOOK).await;
        }
        self.progress.finish();
        let Self {
            client,
            target,
            account,
            progress,
            ..
        } = self;
        drop((target, account, progress));
        let _ = tokio::time::timeout(SIGN_OUT_WAIT, client.sign_out()).await;
        let _ = client.close().await;
    }

    /// One bridge for as long as the program lives. The sign-in is renewed beside it, so
    /// nothing that the bridge knows is lost with a sign-in: open cards, whether approvals are
    /// off, and what is on its way.
    async fn serve(&self) -> Result<(), Refused> {
        let mut account = self.account.lock().await;
        // Before connecting, so that the first events reach the bridge.
        let (sender, messenger_events) = mpsc::channel(EVENT_QUEUE);
        *self.target.lock().unwrap_or_else(PoisonError::into_inner) = sender;
        tokio::select! {
            signed_in = account.sign_in() => signed_in?,
            () = self.attachment.closed() => return Ok(()),
        }
        tokio::select! {
            result = self.bridge(messenger_events) => result,
            refused = account.keep() => Err(refused),
        }
    }

    async fn bridge(&self, messenger_events: mpsc::Receiver<Event>) -> Result<(), Refused> {
        let messenger = SdkMessenger::new(self.client.clone()).map_err(|_| refused("failed"))?;
        let (owner, conversation) = tokio::select! {
            chat = self.chat(&messenger) => chat?,
            () = self.attachment.closed() => return Ok(()),
        };
        let (sender, backend_events) = mpsc::unbounded_channel();
        let progress = Arc::clone(&self.progress);
        let mut backend = AttachBackend::new(self.attachment, progress, sender.clone());
        if let Some(tools) = &self.tools {
            tools.sink.attach(sender);
            self.attachment.offer_tools(&tools.link);
            backend = backend.with_tools();
        }
        let bridge = Bridge::new(
            Arc::new(messenger),
            Arc::new(backend),
            backend_events,
            messenger_events,
            Arc::clone(&self.state),
            self.options.clone(),
        )
        .with_chat(owner, conversation);
        let ended = async {
            self.attachment.closed().await;
            tokio::time::sleep(DRAIN).await;
        };
        bridge.run(ended).await.map_err(|error| {
            tracing::warn!(event = "bridge_failed", reason = %error);
            refused("failed")
        })
    }

    /// Waits until the server gives the owner's chat. The device stays the same meanwhile.
    async fn chat(&self, messenger: &SdkMessenger) -> Result<(UserId, ConversationId), Refused> {
        let mut is_online = self.is_online.clone();
        let mut wait = FIRST_WAIT;
        loop {
            let _ = is_online.wait_for(|is_online| *is_online).await;
            let chat = async {
                let owner = messenger.owner().await?;
                Ok((owner, messenger.direct(owner).await?))
            };
            match chat.await {
                Ok(chat) => return Ok(chat),
                Err(error) => may_try_again(&error)?,
            }
            tokio::time::sleep(wait).await;
            wait = LONGEST_WAIT.min(wait * 2);
        }
    }
}

/// Why the client stopped.
enum Loss {
    /// The credentials ended, or the server removed the device.
    SignedOut,
    /// Another device has the session's place.
    InUse,
}

/// Keeps the session signed in.
struct Keeper<'a> {
    attachment: &'a Attachment,
    client: Client,
    sign_in: SessionSignIn,
    lost: mpsc::UnboundedReceiver<Loss>,
    gap: Duration,
    signed_in_at: Option<Instant>,
    state: Arc<StateFile>,
    /// The session's agent in this process.
    agent: Option<UserId>,
    was_online: watch::Receiver<bool>,
    /// How often to try for the session's place; `None`: this process never had it.
    place_tries: Option<usize>,
}

impl Keeper<'_> {
    /// Signs in and connects, and tries for as long as the server is away. Each sign-in is a
    /// new device, so there is one only after a loss.
    async fn sign_in(&mut self) -> Result<(), Refused> {
        if let Some(last) = self.signed_in_at {
            tokio::time::sleep_until(last + self.gap).await;
        }
        let name = computer_name();
        let mut wait = FIRST_WAIT;
        loop {
            let sign_in = self.sign_in.clone();
            let signed_in = self
                .client
                .sign_in_session(sign_in, &name, Platform::Desktop);
            match signed_in.await {
                Ok(account) => {
                    self.is_same_agent(account.user_id)?;
                    break;
                }
                Err(error) => {
                    tracing::info!(event = "sign_in_failed", code = error.code());
                    may_try_again(&error)?;
                }
            }
            self.attachment.tell_state("offline", Some("server_away"));
            tokio::time::sleep(wait).await;
            wait = LONGEST_WAIT.min(wait * 2);
        }
        self.signed_in_at = Some(Instant::now());
        self.client.connect().map_err(|_| refused("failed"))
    }

    /// The server gives the session a new agent once its owner deleted the old one. What is known
    /// of the old chat is of no use for the new one. A bridge that runs cannot change its chat.
    fn is_same_agent(&mut self, agent: UserId) -> Result<(), Refused> {
        let id = Some(agent.to_string());
        if self.state.get().enrolled_user_id != id {
            let fresh = State {
                enrolled_user_id: id,
                ..State::default()
            };
            let saved = self.state.update(|state| *state = fresh);
            saved.map_err(|_| refused("failed"))?;
        }
        match self.agent.replace(agent) {
            Some(before) if before != agent => Err(refused("session_deleted")),
            _ => Ok(()),
        }
    }

    /// Signs in again after each loss; returns when that is of no use.
    async fn keep(&mut self) -> Refused {
        while let Some(loss) = self.lost.recv().await {
            // Online since the last loss: that trouble is over.
            if self.was_online.has_changed().unwrap_or(false) {
                self.was_online.mark_unchanged();
                self.place_tries = Some(IN_USE_TRIES);
            }
            let result = match loss {
                Loss::SignedOut => {
                    self.attachment.tell_state("offline", Some("signed_out"));
                    self.sign_in().await
                }
                Loss::InUse => self.take_place().await,
            };
            if let Err(refused) = result {
                return refused;
            }
        }
        refused("failed")
    }

    /// Only its own old connection can be in the way of a session that was online, and the
    /// server lets that go soon.
    async fn take_place(&mut self) -> Result<(), Refused> {
        let tries = self.place_tries.and_then(|tries| tries.checked_sub(1));
        self.place_tries = Some(tries.ok_or_else(|| refused("session_in_use"))?);
        self.attachment
            .tell_state("offline", Some("session_in_use"));
        tokio::time::sleep(self.gap).await;
        self.client.connect().map_err(|_| refused("failed"))
    }
}

/// Tokens stay in memory, and so does the device: the next run is a new one.
fn open_client(server: &Server<'_>) -> Result<(Client, Events), SdkError> {
    let api_url = server.computer.server();
    let socket_url = server.socket_url.clone();
    let socket_url = socket_url.unwrap_or_else(|| socket_url_of(api_url));
    let mut sdk = Config::new(api_url, &socket_url, ":memory:");
    sdk.attachments = true;
    sdk.files = true;
    sdk.agent_actions = true;
    Client::open(sdk, Arc::new(MemorySecretStore::new()))
}

fn sign_in(
    computer: &Computer,
    record: &Record,
    attachment: &Attachment,
) -> Result<SessionSignIn, Refused> {
    let key = computer.open_key(false).map_err(|problem| match problem {
        Problem::KeyFailed => refused("key_failed"),
        _ => refused("not_connected"),
    })?;
    Ok(SessionSignIn {
        signer: key.signer,
        audience: record.audience.clone(),
        reference: attachment.hello.session_ref.clone(),
        display_name: attachment.hello.shown_title(),
    })
}

/// The session works in its own folder and nowhere else.
fn options(folder: &Path, dir: &Path, attachment: &Attachment) -> BridgeOptions {
    let files = FilesConfig::default();
    BridgeOptions {
        roots: vec![folder.to_owned()],
        default_folder: folder.to_owned(),
        default_mode: attachment.hello.mode(),
        own_agents_in_bypass: false,
        files: Some(files.setup(folder, &dir.join("send-staging"))),
    }
}

fn refused(code: &str) -> Refused {
    Refused(code.to_owned())
}

/// `Err` for what only the person can change; everything else is a server that is away.
fn may_try_again(error: &SdkError) -> Result<(), Refused> {
    let code = error.code();
    match code {
        "owner_sign_in_needed"
        | "computer_disconnected"
        | "computer_expired"
        | "not_connected"
        | "session_limit" => Err(refused(code)),
        "not_found" | "sign_in_not_permitted" => Err(refused("not_offered")),
        "token_invalid" => Err(refused("clock_or_address")),
        "signer" => Err(refused("key_failed")),
        _ => Ok(()),
    }
}

/// The client's events for the bridge. The program hears of the connection on the way. A lost
/// sign-in goes to the [`Keeper`]; to the bridge it is a connection that comes back.
struct Told {
    events: Events,
    attachment: Attachment,
    online: watch::Sender<bool>,
    losses: mpsc::UnboundedSender<Loss>,
}

#[async_trait]
impl EventSource for Told {
    async fn next_event(&mut self) -> Option<Event> {
        loop {
            let event = self.events.next().await?;
            let state = match event {
                Event::SignedOut | Event::DeviceRemoved => continue,
                Event::ConnectionStateChanged(state) => state,
                event => return Some(event),
            };
            let is_online = state == ConnectionState::Connected;
            self.online
                .send_if_modified(|was| std::mem::replace(was, is_online) != is_online);
            let loss = match state {
                ConnectionState::Connected => {
                    self.attachment.tell_state("online", None);
                    None
                }
                ConnectionState::Reconnecting { .. } => {
                    self.attachment.tell_state("offline", Some("server_away"));
                    None
                }
                ConnectionState::SignedOut | ConnectionState::DeviceRemoved => {
                    Some(Loss::SignedOut)
                }
                ConnectionState::SessionInUse => Some(Loss::InUse),
                _ => None,
            };
            let state = match loss {
                Some(loss) => {
                    let _ = self.losses.send(loss);
                    ConnectionState::Connecting
                }
                None => state,
            };
            return Some(Event::ConnectionStateChanged(state));
        }
    }
}
