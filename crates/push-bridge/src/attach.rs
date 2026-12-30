//! `attach`: the agent of one session that runs in another program (docs/agent-bridge.md,
//! "Attach to a session"). The program started this bridge; when it closes the pipes, the
//! bridge goes offline and ends.

use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use push_sdk::{
    Client, Config, ConnectionState, Event, Events, MemorySecretStore, Platform, SdkError,
    SessionSignIn,
};
use tokio::sync::{mpsc, watch};

use crate::coda::backend::attach::{AttachBackend, Attachment, Progress};
use crate::computer::{Computer, Record};
use crate::config::{computer_name, socket_url_of};
use crate::core::{Bridge, BridgeError, BridgeOptions};
use crate::files::config::FilesConfig;
use crate::forward::{EventSource, forward};
use crate::messenger::{EVENT_QUEUE, SdkMessenger};
use crate::state::{self, StateFile};
use crate::tools::serving::{Tools, serve_tools};

/// The first and the longest wait before another try.
const FIRST_WAIT: Duration = Duration::from_secs(2);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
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
    sign_in: SessionSignIn,
    state: Arc<StateFile>,
    options: BridgeOptions,
    tools: Option<Tools>,
    progress: Arc<Progress>,
    /// Whether the messenger was connected since the last try.
    was_online: watch::Receiver<bool>,
}

/// What a try to serve ended with.
enum Ended {
    /// The program is gone.
    Closed,
    /// Try again; the code says why.
    Lost(String),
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
        let (online, was_online) = watch::channel(false);
        let progress = Progress::new(Arc::clone(&state));
        let target = forward(Told {
            events,
            progress: Arc::clone(&progress),
            attachment: attachment.clone(),
            online,
        });
        Ok(Self {
            attachment,
            client,
            target,
            sign_in: sign_in(computer, &record, attachment)?,
            state,
            progress,
            options: options(&hello.folder, &dir, attachment),
            tools: serve_tools(&dir),
            was_online,
        })
    }

    async fn run(self) -> Result<(), Refused> {
        let progress = Arc::clone(&self.progress);
        tokio::select! {
            result = self.serve() => result,
            () = progress.keep() => Ok(()),
        }
    }

    async fn serve(mut self) -> Result<(), Refused> {
        let mut wait = FIRST_WAIT;
        let result = loop {
            match self.try_once().await {
                Ok(Ended::Closed) => break Ok(()),
                Err(refused) => break Err(refused),
                Ok(Ended::Lost(code)) => {
                    tracing::info!(event = "attach_lost", code = code.as_str());
                    self.attachment.tell_state("offline", Some(&code));
                }
            }
            if *self.was_online.borrow_and_update() {
                wait = FIRST_WAIT;
            }
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.attachment.closed() => break Ok(()),
            }
            wait = LONGEST_WAIT.min(wait * 2);
        };
        if result.is_ok() {
            self.progress.finish();
        }
        if let Some(tools) = &self.tools {
            tools.serving.abort();
        }
        // The device is this process's alone: without this, a few restarts would fill the
        // session's devices.
        let _ = tokio::time::timeout(SIGN_OUT_WAIT, self.client.sign_out()).await;
        let _ = self.client.close().await;
        result
    }

    /// Signs in and serves the session until something ends it.
    async fn try_once(&self) -> Result<Ended, Refused> {
        let name = computer_name();
        let sign_in = self
            .client
            .sign_in_session(self.sign_in.clone(), &name, Platform::Desktop);
        let signed_in = tokio::select! {
            signed_in = sign_in => signed_in,
            () = self.attachment.closed() => return Ok(Ended::Closed),
        };
        if let Err(error) = signed_in {
            return lost_or_refused(&error);
        }
        // Before connecting, so that the first events reach this run.
        let (sender, messenger_events) = mpsc::channel(EVENT_QUEUE);
        *self.target.lock().unwrap_or_else(PoisonError::into_inner) = sender;
        self.client.connect().map_err(|_| refused("failed"))?;
        let messenger = SdkMessenger::new(self.client.clone()).map_err(|_| refused("failed"))?;
        let (sender, backend_events) = mpsc::unbounded_channel();
        let mut backend =
            AttachBackend::new(self.attachment, Arc::clone(&self.progress), sender.clone());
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
        );
        let attachment = self.attachment.clone();
        let ended = async move {
            attachment.closed().await;
            tokio::time::sleep(DRAIN).await;
        };
        match bridge.run(ended).await {
            Ok(()) => Ok(Ended::Closed),
            Err(BridgeError::SessionInUse) => Err(refused("session_in_use")),
            Err(BridgeError::Messenger(error)) => lost_or_refused(&error),
            Err(BridgeError::SignedOut | BridgeError::DeviceRemoved) => {
                Ok(Ended::Lost("signed_out".to_owned()))
            }
            Err(BridgeError::OpenedElsewhere | BridgeError::Closed) => Err(refused("failed")),
        }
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
    let key = computer
        .open_key(false)
        .map_err(|_| refused("not_connected"))?;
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

/// Whether to try again. The server names what only the person can change; everything else
/// is a server that is away.
fn lost_or_refused(error: &SdkError) -> Result<Ended, Refused> {
    let code = error.code();
    match code {
        "owner_sign_in_needed"
        | "computer_disconnected"
        | "computer_expired"
        | "not_connected"
        | "session_limit"
        | "session_in_use" => Err(refused(code)),
        "not_found" | "sign_in_not_permitted" => Err(refused("not_offered")),
        "token_invalid" => Err(refused("clock_or_address")),
        "signer" => Err(refused("key_failed")),
        _ => Ok(Ended::Lost("server_away".to_owned())),
    }
}

/// The client's events. The program hears of the connection on the way.
struct Told {
    events: Events,
    progress: Arc<Progress>,
    attachment: Attachment,
    online: watch::Sender<bool>,
}

#[async_trait]
impl EventSource for Told {
    async fn next_event(&mut self) -> Option<Event> {
        let event = self.events.next().await;
        if let Some(Event::ConnectionStateChanged(state)) = &event {
            self.progress
                .set_online(*state == ConnectionState::Connected);
            match state {
                ConnectionState::Connected => {
                    self.online.send_replace(true);
                    self.attachment.tell_state("online", None);
                }
                ConnectionState::Reconnecting { .. } => {
                    self.attachment.tell_state("offline", Some("server_away"));
                }
                _ => {}
            }
        }
        event
    }
}
