//! [`AttachBackend`]: a session that runs in another program, such as Coda's terminal. That
//! program started the bridge and speaks over the bridge's own stdin and stdout, in the role
//! of `coda serve` (docs/agent-bridge.md, "Attach to a session"). The bridge never starts or
//! stops the session, and it never answers for the person: a request that nobody answered in
//! the chat stays open in the terminal.

mod closing;
mod history;
mod progress;
mod texts;

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

pub use progress::Progress;
use texts::Texts;

use super::requests::{asked, is_cut, reply_for};
use super::{
    CALL_TIMEOUT, CODA_MAX_IMAGE_BYTES, METHOD_NOT_FOUND, Session, flag, lock, not_running,
    optional_text, text, wire_images,
};
use crate::backend::{
    Answer, Asker, Backend, BackendCommand, BackendError, BackendEvent, BackendRequest,
    BackendStatus, Capability, CommandReply, ContactId, ContactInfo, ErrorKind, PendingMessages,
    PermissionMode, PromptImage, Responder, StartOptions, Started, SteerOutcome, Taken, TextFormat,
    WindowNews, unsupported,
};
use crate::coda::mcp_config::{ToolsLink, push_server};
use crate::coda::rpc::{Incoming, RpcPeer};
use crate::mask;
use crate::session_name::session_name;
use crate::tools::{SESSION_ENV, mcp::SERVER_NAME};

/// The version of this protocol.
pub const ATTACH_PROTOCOL: u32 = 1;

/// What this bridge offers beside the first form of the protocol, for the answer to the greeting.
const FEATURES: [&str; 5] = ["title", "sender", "gate", "delivery", "longTexts"];

const HELLO: &str = "attach/hello";
/// How long the program has for its first message.
const HELLO_WAIT: Duration = Duration::from_secs(30);
/// How long the program has to read why the bridge ends.
pub const LAST_WORDS: Duration = Duration::from_secs(5);
const NOT_A_HELLO: i64 = -32600;
const OTHER_PROTOCOL: i64 = -32010;
/// A card waits as long as the terminal does: a card that ran out would be an answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A long prompt from the terminal is cut in the chat.
const SHOWN_CHARS: usize = 4_000;

/// The program's first message.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    protocol_version: u32,
    /// Names the session for the server: a hash, never the program's own session id.
    pub session_ref: String,
    pub folder: PathBuf,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    permission_mode: String,
    #[serde(default)]
    has_goal: bool,
    /// Whether the session takes images.
    #[serde(default)]
    images: bool,
    /// The program decides itself about each text of the owner's other sessions.
    #[serde(default)]
    gates_sessions: bool,
}

impl Hello {
    /// The session's title, or its folder's name.
    pub fn shown_title(&self) -> String {
        let folder = self.folder.file_name().unwrap_or_default();
        let folder = folder.to_string_lossy();
        let names = [&self.title, folder.as_ref(), "Session"].map(session_name);
        let name = names.into_iter().find(|name| !name.is_empty());
        name.unwrap_or_default()
    }

    /// A mode that this version does not know counts as one without approvals.
    pub fn mode(&self) -> PermissionMode {
        self.known_mode()
            .unwrap_or(PermissionMode::BypassPermissions)
    }

    fn known_mode(&self) -> Option<PermissionMode> {
        PermissionMode::parse(&self.permission_mode)
    }

    fn has_good_reference(&self) -> bool {
        let is_good = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
        (16..=128).contains(&self.session_ref.len()) && self.session_ref.bytes().all(is_good)
    }
}

/// Why no session was attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AttachError {
    #[error("the program sent no attach/hello")]
    NoHello,
    #[error("the first message is not a good attach/hello")]
    BadHello,
    #[error("the program speaks another version of the attach protocol")]
    OtherProtocol,
}

/// The program at the other end, after its greeting. Clones share the connection.
#[derive(Clone)]
pub struct Attachment {
    pub hello: Arc<Hello>,
    peer: RpcPeer,
    /// One backend at a time reads; what comes between two of them waits.
    incoming: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Incoming>>>,
    /// The last name that the program gave the session after its greeting.
    titles: Arc<watch::Sender<Option<String>>>,
}

impl Attachment {
    /// Waits for the greeting and answers it.
    pub async fn accept<R, W>(reader: R, writer: W) -> Result<Self, AttachError>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let (peer, mut incoming) = RpcPeer::new(reader, writer);
        let first = tokio::time::timeout(HELLO_WAIT, incoming.recv()).await;
        let (id, method, params) = match first {
            Ok(Some(Incoming::Request { id, method, params })) => (id, method, params),
            Ok(Some(Incoming::Notification { .. })) => return Err(AttachError::BadHello),
            _ => return Err(AttachError::NoHello),
        };
        // The version first: another version may have other fields.
        let version = params.get("protocolVersion").and_then(Value::as_u64);
        if method == HELLO && version.is_some_and(|version| version != u64::from(ATTACH_PROTOCOL)) {
            refuse(&peer, id, OTHER_PROTOCOL, "protocol_not_supported").await;
            return Err(AttachError::OtherProtocol);
        }
        let hello = serde_json::from_value::<Hello>(params).ok();
        match hello.filter(|hello| method == HELLO && hello.has_good_reference()) {
            Some(hello) => {
                peer.respond(
                    id,
                    json!({ "protocolVersion": hello.protocol_version, "features": FEATURES }),
                );
                Ok(Self {
                    hello: Arc::new(hello),
                    peer,
                    incoming: Arc::new(tokio::sync::Mutex::new(incoming)),
                    titles: Arc::default(),
                })
            }
            None => {
                refuse(&peer, id, NOT_A_HELLO, "bad_hello").await;
                Err(AttachError::BadHello)
            }
        }
    }

    /// Tells the program how the connection to the messenger is; `code` says why it failed.
    pub fn tell_state(&self, state: &str, code: Option<&str>) {
        self.peer
            .notify("attach/state", json!({ "state": state, "code": code }));
    }

    /// Gives the program the bridge's tools for its engine, as an MCP server. The token is in
    /// this pipe only, never in a file.
    pub fn offer_tools(&self, link: &ToolsLink) {
        let mut server = push_server(link);
        server["name"] = json!(SERVER_NAME);
        server["env"][SESSION_ENV] = json!("1");
        self.peer.notify("attach/tools", server);
    }

    /// The new names of the session, each cleaned and never empty.
    pub fn titles(&self) -> watch::Receiver<Option<String>> {
        self.titles.subscribe()
    }

    /// Resolves once the program is gone.
    pub async fn closed(&self) {
        self.peer.closed().await;
    }
}

/// Refuses the greeting, and gives the program time to read why: the bridge ends after this.
async fn refuse(peer: &RpcPeer, id: Value, code: i64, message: &str) {
    peer.respond_error(id, code, message);
    let _ = tokio::time::timeout(LAST_WORDS, peer.closed()).await;
}

/// The [`Backend`] of an [`Attachment`].
pub struct AttachBackend {
    session: Arc<Session>,
    reading: JoinHandle<()>,
    /// What comes live is read once the chat has what it missed.
    may_read: watch::Sender<bool>,
    is_caught_up: AtomicBool,
    progress: Arc<Progress>,
    hello: Arc<Hello>,
    /// The program's engine can have the bridge's tools: it answers other agents with them.
    has_tools: bool,
    texts: Arc<Texts>,
    /// How often the bridge stopped the session.
    stops: AtomicU64,
}

impl Drop for AttachBackend {
    fn drop(&mut self) {
        self.reading.abort();
    }
}

impl AttachBackend {
    pub fn new(
        attachment: &Attachment,
        progress: Arc<Progress>,
        events: mpsc::UnboundedSender<BackendEvent>,
    ) -> Self {
        let hello = &attachment.hello;
        let peer = attachment.peer.clone();
        let session = Session::on(peer, hello.folder.clone(), hello.mode(), events);
        let reader = Reader {
            session: Arc::clone(&session),
            open: Arc::default(),
            progress: Arc::clone(&progress),
            titles: Arc::clone(&attachment.titles),
            texts: Arc::default(),
        };
        let texts = Arc::clone(&reader.texts);
        let (may_read, mut allowed) = watch::channel(false);
        let incoming = Arc::clone(&attachment.incoming);
        let reading = tokio::spawn(async move {
            let _ = allowed.wait_for(|may_read| *may_read).await;
            let mut incoming = incoming.lock().await;
            while let Some(message) = incoming.recv().await {
                reader.take(message);
            }
        });
        Self {
            session,
            reading,
            may_read,
            is_caught_up: AtomicBool::new(false),
            progress,
            hello: Arc::clone(hello),
            has_tools: false,
            texts,
            stops: AtomicU64::new(0),
        }
    }

    /// The owner's other agents may write to the session, which has the tools to answer.
    pub fn with_tools(mut self) -> Self {
        self.has_tools = true;
        self
    }

    /// Asks the program for what the chat missed, and shows it. Without an answer the chat says
    /// so, and the next run asks for the same again.
    async fn catch_up(&self) {
        if self.is_caught_up.swap(true, Ordering::SeqCst) {
            return;
        }
        let last = self.progress.last();
        let Some(result) = self.history(last.as_deref()).await else {
            self.progress.stay();
            if !self.session.is_running() {
                return;
            }
            let note = "What happened while this chat was offline is only in the terminal.";
            return self.session.emit(vec![BackendEvent::Note(note.to_owned())]);
        };
        let missed = history::missed(&result, last.is_none());
        self.session
            .emit(missed.message.map(BackendEvent::Note).into_iter().collect());
        if let Some(newest) = missed.newest {
            self.progress.reached(newest);
        }
    }
}

/// The open requests, by the text of the program's id. Sending says: answered there.
type Open = Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>;

struct Reader {
    session: Arc<Session>,
    open: Open,
    progress: Arc<Progress>,
    titles: Arc<watch::Sender<Option<String>>>,
    texts: Arc<Texts>,
}

impl Reader {
    fn take(&self, message: Incoming) {
        match message {
            Incoming::Request { id, method, params } => self.ask(id, &method, &params),
            Incoming::Notification { method, params } => self.told(&method, &params),
            // The program ended: the bridge ends too, so nothing is to be restarted.
            Incoming::Closed { .. } => {}
        }
    }

    fn told(&self, method: &str, params: &Value) {
        match method {
            "attach/prompt" => {
                self.prompted(params);
                self.reached(params);
            }
            "attach/entry" => self.reached(params),
            "attach/approvals" => self.approvals_changed(params),
            "attach/note" => self.note(&text(params, "text")),
            "attach/title" => self.renamed(&text(params, "title")),
            "attach/promptState" => {
                let event = self.texts.reported(params);
                self.session.emit(event.into_iter().collect());
            }
            "attach/requestResolved" => {
                let id = params.get("id").map(Value::to_string).unwrap_or_default();
                if let Some(resolved) = lock(&self.open).remove(&id) {
                    let _ = resolved.send(());
                }
            }
            _ => {
                let events = self.session.on_notification(method, params);
                self.session.emit(events);
            }
        }
    }

    fn approvals_changed(&self, params: &Value) {
        let mode = PermissionMode::parse(&text(params, "permissionMode"));
        self.session.emit(vec![BackendEvent::ApprovalsChanged {
            mode,
            has_goal: flag(params, "hasGoal"),
        }]);
    }

    fn renamed(&self, title: &str) {
        let title = session_name(title);
        if !title.is_empty() {
            self.titles.send_replace(Some(title));
        }
    }

    fn reached(&self, params: &Value) {
        if let Some(id) = optional_text(params, "id") {
            self.progress.reached(id);
        }
    }

    /// A prompt began. The chat does not have those from elsewhere yet. Its own come back as
    /// `remote`, and do not run again from then on.
    fn prompted(&self, params: &Value) {
        let asked_by = |asker| self.session.emit(vec![BackendEvent::AskedBy(asker)]);
        let from = match text(params, "origin").as_str() {
            "terminal" => {
                asked_by(Asker::Terminal);
                "From the terminal"
            }
            "schedule" => {
                asked_by(Asker::Nobody);
                "From a schedule"
            }
            "agent" => return asked_by(Asker::Agent),
            "remote" => {
                let began = BackendEvent::PromptBegan(text(params, "text"));
                return self.session.emit(vec![began]);
            }
            _ => return,
        };
        self.note(&format!("{from}:\n{}", text(params, "text")));
    }

    fn note(&self, text: &str) {
        if !text.trim().is_empty() {
            let note = BackendEvent::Note(mask::cap(text, SHOWN_CHARS));
            self.session.emit(vec![note]);
        }
    }

    fn ask(&self, id: Value, method: &str, params: &Value) {
        let Some((expect, kind)) = asked(method, params) else {
            let peer = &self.session.peer;
            return peer.respond_error(id, METHOD_NOT_FOUND, "method not found");
        };
        let key = id.to_string();
        let (resolve, resolved) = oneshot::channel();
        lock(&self.open).insert(key.clone(), resolve);
        let (responder, answer) = Responder::new();
        let request = BackendRequest {
            kind,
            is_cut: is_cut(params),
            responder,
        };
        self.session.emit(vec![BackendEvent::Request(request)]);
        let (session, open) = (Arc::clone(&self.session), Arc::clone(&self.open));
        tokio::spawn(async move {
            let answer = tokio::select! {
                biased;
                _ = resolved => return,
                () = session.peer.closed() => return,
                answer = answer => answer,
            };
            // No answer here is no answer at all: the terminal still asks.
            let answer = answer.ok().filter(|answer| *answer != Answer::Decline);
            if let Some(reply) = answer.and_then(|answer| reply_for(expect, answer)) {
                lock(&open).remove(&key);
                session.peer.respond(id, reply);
            }
        });
    }
}

#[async_trait::async_trait]
impl Backend for AttachBackend {
    fn name(&self) -> &str {
        "Coda"
    }

    fn text_format(&self) -> TextFormat {
        TextFormat::Markdown
    }

    fn capabilities(&self) -> BTreeSet<Capability> {
        BTreeSet::from([Capability::Steer, Capability::PlanApproval])
    }

    fn asks_elsewhere(&self) -> bool {
        true
    }

    fn is_attached(&self) -> bool {
        true
    }

    fn is_program_closed(&self) -> bool {
        !self.session.is_running()
    }

    fn answer_timeout(&self) -> Duration {
        ANSWER_TIMEOUT
    }

    fn accepts_contacts(&self) -> bool {
        self.has_tools
    }

    fn starts_with_goal(&self) -> bool {
        self.hello.has_goal
    }

    fn is_mode_known(&self) -> bool {
        self.hello.known_mode().is_some()
    }

    /// Another agent's text, marked as such: the program asks for each risky tool while the
    /// session works on it.
    async fn contact_prompt(
        &self,
        contact: ContactId,
        info: ContactInfo,
        text: &str,
        taken: Taken,
    ) -> Result<(), BackendError> {
        self.give_text((contact, info), text, taken).await
    }

    fn gates_sessions(&self) -> bool {
        self.hello.gates_sessions
    }

    fn tell_window(&self, news: WindowNews) {
        let name = |who: &ContactInfo| json!({ "handle": who.handle, "title": who.title });
        let (method, params) = match news {
            WindowNews::Delivery { to, state } => {
                let mut params = name(&to);
                params["state"] = json!(state.as_str());
                ("attach/delivery", params)
            }
            WindowNews::Refused(from) => ("attach/refused", name(&from)),
        };
        self.session.peer.notify(method, params);
    }

    fn accepts_images(&self) -> bool {
        self.hello.images
    }

    fn steers_images(&self) -> bool {
        self.hello.images
    }

    fn max_image_bytes(&self) -> usize {
        CODA_MAX_IMAGE_BYTES
    }

    async fn prompt_with_images(
        &self,
        text: &str,
        images: &[PromptImage],
    ) -> Result<(), BackendError> {
        let mut params = prompt(text, "remote");
        params["images"] = wire_images(images);
        self.unless_it_closes(self.session.prompt(params)).await
    }

    async fn steer_with_images(
        &self,
        text: &str,
        images: &[PromptImage],
    ) -> Result<SteerOutcome, BackendError> {
        let mut params = prompt(text, "remote");
        params["images"] = wire_images(images);
        self.unless_it_closes(self.session.steer(params)).await
    }

    /// The session runs already.
    async fn start(&self, _options: StartOptions) -> Result<Started, BackendError> {
        if !self.session.is_running() {
            return Err(not_running(HELLO, "exited"));
        }
        self.catch_up().await;
        self.may_read.send_replace(true);
        Ok(Started {
            session_id: "attached".to_owned(),
            engine_instance: None,
            version: None,
            restored: None,
        })
    }

    /// The session goes on in its terminal.
    async fn stop(&self) {}

    async fn prompt(&self, text: &str) -> Result<(), BackendError> {
        let call = self.session.prompt(prompt(text, "remote"));
        self.unless_it_closes(call).await
    }

    async fn steer(&self, text: &str) -> Result<SteerOutcome, BackendError> {
        let call = self.session.steer(prompt(text, "remote"));
        self.unless_it_closes(call).await
    }

    async fn interrupt(&self) -> Result<(), BackendError> {
        self.stop_work().await.map(drop)
    }

    /// The program stops also what the bridge does not see. An older one does not say whether there
    /// was something.
    async fn stop_work(&self) -> Result<Option<bool>, BackendError> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        let call = self
            .session
            .call("session/interrupt", json!({}), Some(CALL_TIMEOUT));
        let answer = call.await?;
        Ok(answer.get("stopped").and_then(Value::as_bool))
    }

    async fn command(&self, _command: BackendCommand) -> Result<CommandReply, BackendError> {
        Err(unsupported("command"))
    }

    async fn status(&self) -> Result<BackendStatus, BackendError> {
        let state = self
            .session
            .call("session/getState", json!({}), Some(CALL_TIMEOUT))
            .await;
        match state {
            Ok(state) => Ok(BackendStatus {
                model: optional_text(&state, "model"),
                ..BackendStatus::default()
            }),
            Err(error) if error.kind == ErrorKind::Unsupported => Ok(BackendStatus::default()),
            Err(error) => Err(error),
        }
    }

    async fn pending_messages(
        &self,
        _after: Option<u64>,
        _engine_instance: Option<&str>,
    ) -> Result<PendingMessages, BackendError> {
        Ok(PendingMessages::default())
    }
}

/// A prompt of the owner (`remote`) or of another agent (`agent`). The program takes each id
/// once, so nothing runs twice.
fn prompt(text: &str, origin: &str) -> Value {
    json!({ "text": text, "promptId": uuid::Uuid::now_v7().to_string(), "origin": origin })
}

#[cfg(test)]
pub(crate) mod tests;
