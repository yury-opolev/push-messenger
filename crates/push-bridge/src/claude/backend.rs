//! [`ClaudeBackend`]: the owner's texts into the session, Claude's replies and permission
//! questions out of it. A turn runs from the owner's text to the final reply.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;

use super::gate::Guest;
use super::{Channel, FromClaude, NAME, PermissionQuestion};
use crate::backend::{
    ActivityLabels, Answer, Backend, BackendCommand, BackendError, BackendEvent, BackendRequest,
    BackendStatus, Capability, CommandReply, ContactId, ContactInfo, ErrorKind, PendingMessages,
    RequestKind, Responder, StartOptions, Started, SteerOutcome, Taken, TextFormat, TurnSource,
    unsupported,
};
use crate::coda::frame::marked_frame;
use crate::config::OwnAgentTools;

/// How long a card waits. The question is open in the terminal too, so there is no hurry.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// How long the core may take to say that a contact is still the owner's own agent.
const CONFIRM_WAIT: Duration = Duration::from_secs(10);
/// What the owner reads when Claude finished and wrote nothing at all.
pub const NO_REPLY: &str = "(Claude finished without a reply here. Its terminal shows more.)";
/// Claude's lines in the owner's `/help`.
pub const HELP: &str = "This agent is a Claude Code session in a terminal. What you send while \
    it works waits until it is done. Only the terminal can stop it, start a new session or \
    change the folder.";

const SESSION: &str = "claude";

/// The running turn.
struct Turn {
    has_text: bool,
    /// The next text follows another one in the same message.
    needs_gap: bool,
    /// Dropped when the turn ends: `prompt` waits for that.
    _running: oneshot::Sender<()>,
}

struct Shared {
    channel: Channel,
    events: mpsc::UnboundedSender<BackendEvent>,
    turn: Mutex<Option<Turn>>,
    /// Permission questions that wait for the owner.
    questions: Mutex<JoinSet<()>>,
}

/// One Claude Code session as the agent.
pub struct ClaudeBackend {
    shared: Arc<Shared>,
    recorded: AtomicBool,
    running: watch::Sender<bool>,
    /// Texts go to Claude one at a time, in their order.
    order: tokio::sync::Mutex<()>,
    /// Claude writes to others and hears them.
    has_contacts: bool,
}

impl ClaudeBackend {
    /// The session behind `channel`, reporting through `events`. With `has_contacts`, Claude
    /// writes to others, and hears them when its tools are gated.
    pub fn new(
        channel: Channel,
        events: mpsc::UnboundedSender<BackendEvent>,
        has_contacts: bool,
    ) -> Self {
        if has_contacts {
            channel.actions().attach(events.clone());
        }
        let mut incoming = channel.listen();
        let shared = Arc::new(Shared {
            channel,
            events,
            turn: Mutex::default(),
            questions: Mutex::default(),
        });
        let listening = Arc::clone(&shared);
        tokio::spawn(async move {
            while let Some(message) = incoming.recv().await {
                listening.on_claude(message);
            }
        });
        Self {
            shared,
            recorded: AtomicBool::new(false),
            running: watch::Sender::new(false),
            order: tokio::sync::Mutex::default(),
            has_contacts,
        }
    }

    /// Runs the turn that `begin` starts with what `prepare` gives, once Claude is idle; `Err`
    /// when the bridge stops. It prepares again when Claude began something else meanwhile.
    async fn take_turn<T, F>(
        &self,
        prepare: impl Fn() -> F,
        begin: impl FnOnce(&Shared, T) -> oneshot::Receiver<()>,
    ) -> Result<(), BackendError>
    where
        F: Future<Output = Result<T, BackendError>>,
    {
        let next = async {
            let order = self.order.lock().await;
            loop {
                self.shared.channel.idle().await;
                let prepared = prepare().await;
                if prepared.is_err() || self.shared.channel.is_idle() {
                    return (order, prepared);
                }
            }
        };
        let (_order, prepared) = tokio::select! {
            biased;
            () = self.stopped() => return Err(not_running()),
            next = next => next,
        };
        let _ = begin(&self.shared, prepared?).await;
        Ok(())
    }

    /// Resolves when the bridge stops the backend.
    async fn stopped(&self) {
        let mut running = self.running.subscribe();
        let _ = running.wait_for(|running| !running).await;
    }
}

impl Shared {
    fn turn(&self) -> MutexGuard<'_, Option<Turn>> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn emit(&self, event: BackendEvent) {
        let _ = self.events.send(event);
    }

    fn questions(&self) -> MutexGuard<'_, JoinSet<()>> {
        self.questions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn on_claude(&self, message: FromClaude) {
        // Claude goes on, so its questions were answered in the terminal.
        if !matches!(message, FromClaude::Permission(_)) {
            *self.questions() = JoinSet::new();
        }
        match message {
            FromClaude::Reply { text, more } => self.on_reply(text, more),
            FromClaude::Permission(question) => self.ask(question),
            FromClaude::Idle { text } => {
                self.finish_unanswered(text);
                self.channel.set_idle();
            }
        }
    }

    /// Starts the turn of the owner's text; the receiver ends with it.
    fn begin(&self, text: &str, recorded: bool) -> oneshot::Receiver<()> {
        let ended = self.open_turn(TurnSource::Prompt, None);
        self.channel.push_owner_text(text, recorded);
        ended
    }

    /// Starts the turn of a contact's text. The owner sees whose it is, and what Claude
    /// says about it.
    fn begin_contact(
        &self,
        info: &ContactInfo,
        text: &str,
        is_confirmed: bool,
    ) -> oneshot::Receiver<()> {
        let (framed, mark) = marked_frame(info, text);
        let guest = Guest {
            is_confirmed,
            ..Guest::from(info)
        };
        let title = format!("Message from {}", guest.name());
        let ended = self.open_turn(TurnSource::Engine, Some(title));
        self.channel.push_contact_text(&framed, &mark, guest);
        ended
    }

    /// Whether the message of `contact` gets an own agent's rule; `Err` when the session takes
    /// no more messages.
    async fn admit(&self, contact: &ContactId, info: &ContactInfo) -> Result<bool, BackendError> {
        if self.channel.is_full() {
            tracing::warn!(event = "claude_contacts_full");
            return Err(full());
        }
        Ok(self.confirms(contact.clone(), info).await)
    }

    /// Whether the core still knows `contact` as the owner's own agent. Asked only when it
    /// makes a difference.
    async fn confirms(&self, contact: ContactId, info: &ContactInfo) -> bool {
        if !info.is_own_agent || self.channel.own_agent_tools() == OwnAgentTools::Ask {
            return false;
        }
        let (confirm, answer) = oneshot::channel();
        self.emit(BackendEvent::OwnAgentTurn { contact, confirm });
        let answer = tokio::time::timeout(CONFIRM_WAIT, answer).await;
        matches!(answer, Ok(Ok(true)))
    }

    fn open_turn(&self, source: TurnSource, title: Option<String>) -> oneshot::Receiver<()> {
        let (running, ended) = oneshot::channel();
        *self.turn() = Some(Turn {
            has_text: title.is_some(),
            needs_gap: title.is_some(),
            _running: running,
        });
        self.emit(BackendEvent::TurnStarted { source });
        if let Some(title) = title {
            self.emit(BackendEvent::TextDelta(title));
        }
        ended
    }

    /// A reply is part of the running turn, else a turn of its own.
    fn on_reply(&self, text: String, more: bool) {
        let mut turn = self.turn();
        let is_own = turn.is_none();
        if is_own {
            self.emit(BackendEvent::TurnStarted {
                source: TurnSource::Engine,
            });
        }
        let follows = turn.as_ref().is_some_and(|turn| turn.needs_gap);
        let gap = if follows { "\n\n" } else { "" };
        self.emit(BackendEvent::TextDelta(format!("{gap}{text}")));
        match turn.as_mut() {
            Some(turn) if more => {
                turn.has_text = true;
                turn.needs_gap = true;
            }
            _ => self.end(&mut turn),
        }
    }

    /// Claude is done. A turn still open had no final reply: Claude's last `text` in the
    /// terminal takes its place.
    fn finish_unanswered(&self, text: Option<String>) {
        let has_text = match self.turn().as_ref() {
            Some(open) => open.has_text,
            None => return,
        };
        match text {
            Some(text) => self.on_reply(text, false),
            None if has_text => self.end(&mut self.turn()),
            None => self.on_reply(NO_REPLY.to_owned(), false),
        }
    }

    fn end(&self, turn: &mut Option<Turn>) {
        self.emit(BackendEvent::TurnEnded { interrupted: false });
        *turn = None;
    }

    /// Asks the owner. Only a clear yes allows the tool.
    fn ask(&self, question: PermissionQuestion) {
        let PermissionQuestion { id, tool, preview } = question;
        let preview = match self.channel.guest() {
            Some(guest) => format!("For a message from {}.\n\n{preview}", guest.name()),
            None => preview,
        };
        // What follows a card is a new message.
        if let Some(turn) = self.turn().as_mut() {
            turn.needs_gap = false;
        }
        let (responder, answer) = Responder::new();
        self.emit(BackendEvent::Request(BackendRequest {
            kind: RequestKind::Permission { tool, preview },
            responder,
        }));
        let channel = self.channel.clone();
        self.questions().spawn(async move {
            let allowed = matches!(answer.await, Ok(Answer::Permission(true)));
            channel.answer_permission(&id, allowed);
        });
    }
}

fn not_running() -> BackendError {
    BackendError {
        method: "prompt".to_owned(),
        code: "not_running".to_owned(),
        message: "the Claude session is not connected".to_owned(),
        kind: ErrorKind::NotRunning,
    }
}

fn full() -> BackendError {
    BackendError {
        method: "contact_prompt".to_owned(),
        code: "too_many_waiting".to_owned(),
        message: "too many messages wait in this session; try again later".to_owned(),
        kind: ErrorKind::Refused,
    }
}

#[async_trait::async_trait]
impl Backend for ClaudeBackend {
    fn name(&self) -> &str {
        NAME
    }

    fn capabilities(&self) -> BTreeSet<Capability> {
        BTreeSet::new()
    }

    fn text_format(&self) -> TextFormat {
        TextFormat::Markdown
    }

    fn asks_elsewhere(&self) -> bool {
        true
    }

    fn accepts_contacts(&self) -> bool {
        self.has_contacts && self.shared.channel.is_gated()
    }

    async fn contact_prompt(
        &self,
        contact: ContactId,
        info: ContactInfo,
        text: &str,
        taken: Taken,
    ) -> Result<(), BackendError> {
        let confirmed = || self.shared.admit(&contact, &info);
        self.take_turn(confirmed, |shared, is_confirmed| {
            let ended = shared.begin_contact(&info, text, is_confirmed);
            drop(taken);
            ended
        })
        .await
    }

    fn answer_timeout(&self) -> Duration {
        ANSWER_TIMEOUT
    }

    fn activity_labels(&self) -> ActivityLabels {
        ActivityLabels {
            working: "working".to_owned(),
            ..ActivityLabels::default()
        }
    }

    fn help(&self) -> Option<&str> {
        Some(HELP)
    }

    fn set_recorded(&self, recorded: bool) {
        self.recorded.store(recorded, Ordering::Relaxed);
    }

    /// Claude Code started the bridge, so there is nothing to start.
    async fn start(&self, options: StartOptions) -> Result<Started, BackendError> {
        self.set_recorded(options.recorded);
        tracing::info!(event = "claude_rules", own_agent_tools = ?self.shared.channel.own_agent_tools());
        self.running.send_replace(true);
        Ok(Started {
            session_id: SESSION.to_owned(),
            engine_instance: None,
            version: self.shared.channel.version(),
            restored: None,
        })
    }

    async fn stop(&self) {
        self.running.send_replace(false);
        *self.shared.turn() = None;
    }

    async fn prompt(&self, text: &str) -> Result<(), BackendError> {
        let recorded = self.recorded.load(Ordering::Relaxed);
        self.take_turn(
            || async { Ok(()) },
            |shared, ()| shared.begin(text, recorded),
        )
        .await
    }

    async fn steer(&self, _text: &str) -> Result<SteerOutcome, BackendError> {
        Err(unsupported("steer"))
    }

    async fn interrupt(&self) -> Result<(), BackendError> {
        Err(BackendError {
            method: "stop".to_owned(),
            code: "terminal_only".to_owned(),
            message: "Claude still works. Press Esc in its terminal to stop it".to_owned(),
            kind: ErrorKind::Refused,
        })
    }

    async fn command(&self, _command: BackendCommand) -> Result<CommandReply, BackendError> {
        Err(unsupported("command"))
    }

    async fn status(&self) -> Result<BackendStatus, BackendError> {
        Ok(BackendStatus {
            version: self.shared.channel.version(),
            own_agent_tools: self
                .accepts_contacts()
                .then(|| self.shared.channel.own_agent_tools()),
            ..BackendStatus::default()
        })
    }

    async fn pending_messages(
        &self,
        _after: Option<u64>,
        _engine_instance: Option<&str>,
    ) -> Result<PendingMessages, BackendError> {
        Ok(PendingMessages::default())
    }
}

#[cfg(test)]
#[path = "backend_tests.rs"]
mod tests;
