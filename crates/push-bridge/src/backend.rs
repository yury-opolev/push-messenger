//! The interface between the core and an agent backend (Coda first). The core calls a
//! [`Backend`]; the backend reports back with [`BackendEvent`]s through the
//! `mpsc::UnboundedSender<BackendEvent>` it was built with.
//!
//! Events, requests and answers carry message text, so their `Debug` output shows only
//! what kind they are and how long their text is.

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use crate::actions::ActionRequest;
pub use crate::commands::ScheduleWhen;
pub use contact::{ContactId, ContactInfo, Taken};
pub use responder::{BackendRequest, Responder};
pub use restart::{NotRestored, PrepareOptions, Prepared, Restored};
pub use session_text::{Delivery, WindowNews};
use shown::Length;
pub use status::BackendStatus;

mod contact;
mod responder;
mod restart;
mod session_text;
mod shown;
mod status;

/// How a backend writes the text of its turns and background messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextFormat {
    /// Plain text, shown as it is (`agent.reply@1`): `2 * 3 * 4` stays as typed.
    #[default]
    Plain,
    /// Markdown, shown formatted (`agent.reply@2`, the safe subset the server checks).
    Markdown,
}

/// What a backend can do beyond prompts; the core offers only what the backend has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Capability {
    Steer,
    PlanApproval,
    Tasks,
    Sessions,
    Fork,
    Compact,
    Models,
    Effort,
    PermissionModes,
    Goal,
    AskAside,
    Schedules,
    Skills,
    AgentMessages,
}

/// How the agent asks before it uses a tool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionMode {
    #[default]
    #[serde(rename = "default")]
    Default,
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    #[serde(rename = "plan")]
    Plan,
    /// Every tool runs without asking.
    #[serde(rename = "bypassPermissions")]
    BypassPermissions,
}

impl PermissionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    /// The mode named by [`Self::as_str`].
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "default" => Some(Self::Default),
            "acceptEdits" => Some(Self::AcceptEdits),
            "plan" => Some(Self::Plan),
            "bypassPermissions" => Some(Self::BypassPermissions),
            _ => None,
        }
    }
}

impl fmt::Display for PermissionMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Where and how to start the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartOptions {
    pub folder: PathBuf,
    /// The session to resume; `None` starts a new one.
    pub session: Option<String>,
    pub permission_mode: PermissionMode,
    /// Restore the state the backend saved before a planned restart.
    pub restore: bool,
    /// The owner's conversation is recorded for audit at the start ([`Backend::set_recorded`]).
    pub recorded: bool,
}

/// A started (or resumed) session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub session_id: String,
    /// Identifies the agent process's engine: background messages can be fetched again
    /// only from the same instance.
    pub engine_instance: Option<String>,
    pub version: Option<String>,
    /// What the backend restored after a planned restart; `None` when it restored nothing
    /// (or was not asked to).
    pub restored: Option<Restored>,
}

/// What kind of failure a [`BackendError`] is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    /// A turn is running.
    Busy,
    /// The session is unknown in this folder.
    SessionNotFound,
    /// The agent is not running.
    NotRunning,
    /// The agent refused the call, for example while busy or for bad arguments.
    Refused,
    /// The backend has no such method (an older version).
    Unsupported,
    /// The backend is draining for a restart.
    RestartPending,
    Other,
}

/// A failed call into the backend.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{method} failed ({code}): {message}")]
pub struct BackendError {
    /// The backend's method, for example `session/prompt`.
    pub method: String,
    /// The backend's error code, such as `-32603`, or `exited`.
    pub code: String,
    pub message: String,
    pub kind: ErrorKind,
}

/// How a steer went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteerOutcome {
    Accepted,
    /// No turn is running: send the text as a prompt.
    NoActiveTurn,
    /// The turn is ending: send the text as a prompt once it has ended.
    TurnEnding,
    /// Refused for another reason, in the backend's words.
    Rejected(String),
}

/// What started a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnSource {
    /// The owner's prompt.
    Prompt,
    /// The engine itself, for example after a background task finished.
    Engine,
}

/// Who asked an attached session for work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Asker {
    /// The owner, in the chat.
    Person,
    /// The owner, in the terminal.
    Terminal,
    /// Another agent or session.
    Agent,
    /// A schedule, or the session itself.
    Nobody,
}

/// What the agent asks the owner.
#[derive(Clone, PartialEq, Eq)]
pub enum RequestKind {
    /// May the agent use `tool`? `preview` shows what it would do.
    Permission { tool: String, preview: String },
    Question {
        question: String,
        options: Vec<String>,
        multi_select: bool,
        allow_free_text: bool,
    },
    /// Approve this plan?
    Plan { plan: String },
}

/// The owner's answer to a [`RequestKind`].
#[derive(Clone, PartialEq, Eq)]
pub enum Answer {
    Permission(bool),
    /// The chosen label(s) or the owner's text; never empty.
    Question(String),
    Plan(bool),
    /// No answer: the request is declined.
    Decline,
}

/// How a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Completed,
    Failed,
    Stopped,
}

/// What a backend reports.
pub enum BackendEvent {
    TurnStarted {
        source: TurnSource,
    },
    ThinkingDelta(String),
    TextDelta(String),
    /// The text so far is complete; the next one is another.
    TextEnded,
    ToolStarted {
        id: String,
        tool: String,
        target: String,
        /// The subagent's task description when the tool runs in a subagent.
        task: Option<String>,
    },
    ToolFinished {
        id: String,
        failed: bool,
    },
    Request(BackendRequest),
    /// A message the agent sent on its own, outside a turn's reply.
    AgentMessage {
        cursor: u64,
        label: String,
        text: String,
        /// The agent marked it urgent (`notify_by_call` may call the owner).
        urgent: bool,
    },
    TaskStarted {
        id: String,
        description: String,
        background: bool,
    },
    TaskCompleted {
        id: String,
        description: String,
        status: TaskStatus,
        background: bool,
        report: Option<String>,
    },
    Error(String),
    /// One line or a prompt from the session's own window, to show as it is.
    Note(String),
    /// The permission mode or the goal was changed in the session's own window.
    ApprovalsChanged {
        /// `None`: one that this version does not know.
        mode: Option<PermissionMode>,
        has_goal: bool,
    },
    TurnEnded {
        interrupted: bool,
    },
    /// The backend process stopped or its stream broke; open requests are already declined.
    Exited {
        reason: String,
    },
    /// A reply to an accepted contact's text (see [`Backend::contact_prompt`]).
    ContactReply {
        contact: ContactId,
        text: String,
    },
    /// A question to an accepted contact; only that contact's answer counts.
    ContactRequest {
        contact: ContactId,
        request: BackendRequest,
    },
    /// The backend begins with a text of `contact`, whom it knows as the owner's own agent. Is
    /// that still so? Without a clear yes, the owner is asked about each tool.
    OwnAgentTurn {
        contact: ContactId,
        confirm: tokio::sync::oneshot::Sender<bool>,
    },
    /// What became of the text `text` of `contact`, another session of the owner.
    TextState {
        contact: ContactId,
        text: push_sdk::ClientMsgId,
        state: Delivery,
        /// Dropped once the core knows the state: later texts of the contact may come then.
        taken: Option<Taken>,
    },
    /// The program began with a prompt of the chat, or took it into the running turn. With its
    /// text.
    PromptBegan(String),
    /// A prompt of this one began, or went into the running turn. Comes for those that are not
    /// from the chat.
    AskedBy(Asker),
    /// The engine gave the results of background tasks to a turn that is not seen yet. Without a
    /// prompt, it began that turn by itself.
    ResultsRead,
    /// Another engine runs the session now. The tasks of the old one are gone.
    EngineReplaced,
    /// An action the backend starts on its own (spec 2026-11-09 proactive agents §7.1),
    /// inside or outside a turn; the core answers on the request's oneshot.
    Action(ActionRequest),
}

/// A backend command, from the owner's `/…` commands.
#[derive(Clone, PartialEq, Eq)]
pub enum BackendCommand {
    Compact,
    Models,
    SetModel(String),
    SetEffort(String),
    SetPermissionMode(PermissionMode),
    /// `None` clears the goal.
    SetGoal(Option<String>),
    ListSessions,
    Fork,
    ListTasks,
    StopTask(String),
    AskAside(String),
    ScheduleList,
    ScheduleAdd {
        when: ScheduleWhen,
        prompt: String,
    },
    ScheduleRemove(String),
    Skills,
}

/// A backend command's result, as plain text the core masks before it is sent.
#[derive(Clone, PartialEq, Eq)]
pub struct CommandReply {
    pub text: String,
    /// A new session id (fork).
    pub session: Option<String>,
}

/// Background messages fetched again.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct PendingMessages {
    /// `(cursor, label, text)`, oldest first.
    pub messages: Vec<(u64, String, String)>,
    /// Some messages after the cursor are gone.
    pub lost: bool,
}

/// The activity labels the core shows for a backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityLabels {
    /// While a turn runs and no tool does.
    pub working: String,
    /// While a question card is open.
    pub question: String,
}

impl Default for ActivityLabels {
    fn default() -> Self {
        Self {
            working: "thinking".to_owned(),
            question: "question".to_owned(),
        }
    }
}

/// An image for the backend, its type checked by its content. `Debug` shows its type and
/// size, never its bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct PromptImage {
    /// `image/png`, `image/jpeg`, `image/webp` or `image/gif`.
    pub media_type: String,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for PromptImage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "PromptImage({}, {} bytes)",
            self.media_type,
            self.bytes.len()
        )
    }
}

/// `text` with the note that its `count` images are not shown: what a backend that
/// cannot take images is prompted with.
pub fn without_images(text: &str, count: usize) -> String {
    crate::images::with_note(text, &crate::images::not_shown(count))
}

/// The [`SteerOutcome::Rejected`] reason of a steer with images to a backend that does
/// not [`Backend::steers_images`]: nothing was steered.
pub const STEERING_IMAGES_UNSUPPORTED: &str = "steeringImagesUnsupported";

/// An agent backend the core drives.
#[async_trait::async_trait]
pub trait Backend: Send + Sync + 'static {
    /// "Coda": used in replies such as "(Coda stopped; restarting)".
    fn name(&self) -> &str;
    fn capabilities(&self) -> BTreeSet<Capability>;
    /// How the agent writes its text; plain unless the backend says Markdown.
    fn text_format(&self) -> TextFormat {
        TextFormat::Plain
    }
    /// How long a card waits for the owner's answer.
    fn answer_timeout(&self) -> Duration {
        crate::cards::CARD_TIMEOUT
    }
    /// The agent's questions are open in another place too, such as its terminal. Then a
    /// request whose answer it no longer waits for is closed, and only a plain yes or no
    /// is a typed answer to a permission card: any other text is for the agent.
    fn asks_elsewhere(&self) -> bool {
        false
    }

    /// The session runs in another program's window, which alone may end or replace it. The
    /// owner reads so when a command cannot run here, and when a request was answered there.
    fn is_attached(&self) -> bool {
        false
    }

    /// The program of an attached session is gone, and nothing of it runs any more.
    fn is_program_closed(&self) -> bool {
        false
    }

    /// The program decides itself about each text of the owner's other sessions, so it gets them
    /// all, whatever the mode is. The bridge never decides by the mode for such a program.
    fn gates_sessions(&self) -> bool {
        false
    }

    /// Tells the program in whose window the session runs. It is no prompt and starts nothing.
    fn tell_window(&self, _news: WindowNews) {}

    /// The activity labels while working and while a question is open.
    fn activity_labels(&self) -> ActivityLabels {
        ActivityLabels::default()
    }
    /// The owner's texts sent more than this before the bridge started are not
    /// delivered (a restart does not replay them); `None` delivers them all.
    fn skip_texts_older_than(&self) -> Option<Duration> {
        None
    }
    /// Takes texts from the agent's accepted contacts too (through
    /// [`Backend::contact_prompt`]), not only from its owner. `false` (the default): only
    /// the owner reaches the backend. Asked for each text, so it may change while the
    /// bridge runs (Coda takes contacts only while its process has the tools).
    fn accepts_contacts(&self) -> bool {
        false
    }
    /// A process it starts has a goal from its start arguments: until the goal is cleared,
    /// the agent uses its tools without asking the owner.
    fn starts_with_goal(&self) -> bool {
        false
    }

    /// Whether the permission mode at the start is one that the backend really said. If not, it
    /// counts as one without approvals, but nobody is told so.
    fn is_mode_known(&self) -> bool {
        true
    }

    /// An accepted contact's text, in their direct conversation with the agent; `info`
    /// says who they are. The backend answers with [`BackendEvent::ContactReply`] and
    /// [`BackendEvent::ContactRequest`] naming `contact` (or with a `send_message`
    /// action). It drops `taken` as soon as it has the text, before the turn's end, and
    /// resolves when it is done with it. Called only when [`Backend::accepts_contacts`].
    async fn contact_prompt(
        &self,
        _contact: ContactId,
        _info: ContactInfo,
        _text: &str,
        _taken: Taken,
    ) -> Result<(), BackendError> {
        Err(unsupported("contact/prompt"))
    }
    /// The handle of the user that `request` asks to write to: only when it is a permission
    /// request for the bridge's own `send_message` and nothing else. The core may then
    /// answer it without the owner. `None` (the default): the owner is asked.
    fn message_recipient(&self, _request: &RequestKind) -> Option<String> {
        None
    }
    /// Starts the agent in `options.folder` (restarting its process when the folder
    /// changed or it is not running) and opens `options.session`, or a new session when
    /// `None`. [`ErrorKind::SessionNotFound`] when the session is unknown in that folder.
    async fn start(&self, options: StartOptions) -> Result<Started, BackendError>;
    /// Whether the owner's conversation is recorded for audit, from now on: a backend
    /// tells its agent so in its own context, never in the owner's text. Only the flag:
    /// never the reason, the retention or anyone's opt-out. Ignored by default.
    fn set_recorded(&self, _recorded: bool) {}
    async fn stop(&self);
    /// Runs one prompt; resolves when its turn ends. [`ErrorKind::Busy`] when a turn is
    /// running.
    async fn prompt(&self, text: &str) -> Result<(), BackendError>;
    async fn steer(&self, text: &str) -> Result<SteerOutcome, BackendError>;
    /// Takes images with a prompt or a steer ([`Backend::prompt_with_images`]); `false`
    /// (the default): the core does not download the owner's images, and prompts with
    /// their caption and a note instead.
    fn accepts_images(&self) -> bool {
        false
    }
    /// Takes images with a steer too ([`Backend::steer_with_images`]); `false`: the core
    /// never steers with images, they wait for the turn's end and go with the next
    /// prompt. Asked for each steer (Coda's depends on the process running).
    fn steers_images(&self) -> bool {
        true
    }
    /// The largest image (in bytes) the backend takes; larger ones are refused before
    /// they are downloaded (or once their bytes turn out larger).
    fn max_image_bytes(&self) -> usize {
        push_sdk::MAX_IMAGE_BYTES
    }
    /// [`Backend::prompt`] with `images` (checked by their content); `text` may be
    /// empty. By default the text and a note that the images are not shown.
    async fn prompt_with_images(
        &self,
        text: &str,
        images: &[PromptImage],
    ) -> Result<(), BackendError> {
        self.prompt(&without_images(text, images.len())).await
    }
    /// [`Backend::steer`] with `images`; by default the text and a note. A backend that
    /// does not [`Backend::steers_images`] answers
    /// `Rejected(`[`STEERING_IMAGES_UNSUPPORTED`]`)` without steering.
    async fn steer_with_images(
        &self,
        text: &str,
        images: &[PromptImage],
    ) -> Result<SteerOutcome, BackendError> {
        self.steer(&without_images(text, images.len())).await
    }
    async fn interrupt(&self) -> Result<(), BackendError>;
    /// [`Backend::interrupt`] that says whether there was work to stop. `None`: nobody knows.
    async fn stop_work(&self) -> Result<Option<bool>, BackendError> {
        self.interrupt().await.map(|()| None)
    }
    async fn command(&self, command: BackendCommand) -> Result<CommandReply, BackendError>;
    async fn status(&self) -> Result<BackendStatus, BackendError>;
    /// Background messages after `after` (`None`: from the start) of `engine_instance`.
    async fn pending_messages(
        &self,
        after: Option<u64>,
        engine_instance: Option<&str>,
    ) -> Result<PendingMessages, BackendError>;
    /// Saves the backend's state for a restart after letting running work finish (up to
    /// `options.drain`). [`ErrorKind::Unsupported`] when the backend cannot (the
    /// default).
    async fn prepare_restart(&self, _options: PrepareOptions) -> Result<Prepared, BackendError> {
        Err(unsupported("session/prepareRestart"))
    }
    /// The program file the backend runs, for upgrade detection; `None` when unknown.
    fn executable(&self) -> Option<PathBuf> {
        None
    }
    /// More lines for the owner's `/help` (the backend's own commands); `None` by default.
    fn help(&self) -> Option<&str> {
        None
    }
}

/// A [`ErrorKind::Unsupported`] error for `method`.
pub fn unsupported(method: &str) -> BackendError {
    BackendError {
        method: method.to_owned(),
        code: "unsupported".to_owned(),
        message: "not supported by this backend".to_owned(),
        kind: ErrorKind::Unsupported,
    }
}

impl fmt::Debug for BackendEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TurnStarted { source } => write!(formatter, "TurnStarted({source:?})"),
            Self::ThinkingDelta(delta) => write!(formatter, "ThinkingDelta({:?})", Length(delta)),
            Self::TextDelta(delta) => write!(formatter, "TextDelta({:?})", Length(delta)),
            Self::ToolStarted { id, tool, task, .. } => formatter
                .debug_struct("ToolStarted")
                .field("id", id)
                .field("tool", tool)
                .field("subagent", &task.is_some())
                .finish_non_exhaustive(),
            Self::ToolFinished { id, failed } => formatter
                .debug_struct("ToolFinished")
                .field("id", id)
                .field("failed", failed)
                .finish(),
            Self::Request(request) => write!(formatter, "Request({:?})", request.kind),
            Self::AgentMessage {
                cursor,
                text,
                urgent,
                ..
            } => formatter
                .debug_struct("AgentMessage")
                .field("cursor", cursor)
                .field("text", &Length(text))
                .field("urgent", urgent)
                .finish_non_exhaustive(),
            Self::TaskStarted { id, background, .. } => formatter
                .debug_struct("TaskStarted")
                .field("id", id)
                .field("background", background)
                .finish_non_exhaustive(),
            Self::TaskCompleted {
                id,
                status,
                background,
                ..
            } => formatter
                .debug_struct("TaskCompleted")
                .field("id", id)
                .field("status", status)
                .field("background", background)
                .finish_non_exhaustive(),
            Self::Error(message) => write!(formatter, "Error({:?})", Length(message)),
            Self::TurnEnded { interrupted } => write!(formatter, "TurnEnded({interrupted})"),
            Self::Exited { reason } => write!(formatter, "Exited({:?})", Length(reason)),
            Self::Action(request) => write!(formatter, "Action({})", request.action.kind()),
            _ => self.fmt_contact_event(formatter),
        }
    }
}

impl fmt::Debug for BackendCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SetModel(model) => write!(formatter, "SetModel({model:?})"),
            Self::SetEffort(effort) => write!(formatter, "SetEffort({effort:?})"),
            Self::SetPermissionMode(mode) => write!(formatter, "SetPermissionMode({mode})"),
            Self::SetGoal(goal) => write!(formatter, "SetGoal(set: {})", goal.is_some()),
            Self::StopTask(id) => write!(formatter, "StopTask({id:?})"),
            Self::AskAside(question) => write!(formatter, "AskAside({:?})", Length(question)),
            Self::ScheduleAdd { when, .. } => formatter
                .debug_struct("ScheduleAdd")
                .field("when", when)
                .finish_non_exhaustive(),
            Self::ScheduleRemove(id) => write!(formatter, "ScheduleRemove({id:?})"),
            Self::Compact => formatter.write_str("Compact"),
            Self::Models => formatter.write_str("Models"),
            Self::ListSessions => formatter.write_str("ListSessions"),
            Self::Fork => formatter.write_str("Fork"),
            Self::ListTasks => formatter.write_str("ListTasks"),
            Self::ScheduleList => formatter.write_str("ScheduleList"),
            Self::Skills => formatter.write_str("Skills"),
        }
    }
}

impl fmt::Debug for CommandReply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandReply")
            .field("text", &Length(&self.text))
            .field("session", &self.session)
            .finish()
    }
}

impl fmt::Debug for PendingMessages {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingMessages")
            .field("messages", &self.messages.len())
            .field("lost", &self.lost)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_modes_round_trip_by_name() {
        for mode in [
            PermissionMode::Default,
            PermissionMode::AcceptEdits,
            PermissionMode::Plan,
            PermissionMode::BypassPermissions,
        ] {
            assert_eq!(PermissionMode::parse(mode.as_str()), Some(mode));
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(json, format!("\"{}\"", mode.as_str()));
            assert_eq!(serde_json::from_str::<PermissionMode>(&json).unwrap(), mode);
        }
        assert_eq!(PermissionMode::parse("bypass"), None);
    }

    #[tokio::test]
    async fn a_responder_delivers_its_answer() {
        let (responder, answer) = Responder::new();
        responder.answer(Answer::Permission(true));
        assert_eq!(answer.await, Ok(Answer::Permission(true)));
    }

    #[tokio::test]
    async fn a_dropped_responder_declines() {
        let (responder, answer) = Responder::new();
        drop(responder);
        assert!(answer.await.is_err());
    }

    #[test]
    fn an_image_s_debug_output_shows_its_type_and_size_only() {
        let image = PromptImage {
            media_type: "image/png".into(),
            bytes: b"secret-pixels".to_vec(),
        };
        assert_eq!(format!("{image:?}"), "PromptImage(image/png, 13 bytes)");
    }

    #[test]
    fn debug_output_hides_message_text() {
        let secret = "hunter2-secret-words";
        let (responder, _answer) = Responder::new();
        let shown = [
            format!("{:?}", BackendEvent::TextDelta(secret.into())),
            format!("{:?}", BackendEvent::ThinkingDelta(secret.into())),
            format!(
                "{:?}",
                BackendEvent::ToolStarted {
                    id: "1".into(),
                    tool: "Bash".into(),
                    target: secret.into(),
                    task: Some(secret.into()),
                }
            ),
            format!(
                "{:?}",
                BackendEvent::Request(BackendRequest {
                    is_cut: false,
                    kind: RequestKind::Permission {
                        tool: "Bash".into(),
                        preview: secret.into(),
                    },
                    responder,
                })
            ),
            format!(
                "{:?}",
                RequestKind::Question {
                    question: secret.into(),
                    options: vec![secret.into()],
                    multi_select: false,
                    allow_free_text: true,
                }
            ),
            format!(
                "{:?}",
                RequestKind::Plan {
                    plan: secret.into()
                }
            ),
            format!("{:?}", Answer::Question(secret.into())),
            format!(
                "{:?}",
                BackendEvent::AgentMessage {
                    cursor: 1,
                    label: secret.into(),
                    text: secret.into(),
                    urgent: true,
                }
            ),
            format!(
                "{:?}",
                BackendEvent::TaskCompleted {
                    id: "t".into(),
                    description: secret.into(),
                    status: TaskStatus::Completed,
                    background: true,
                    report: Some(secret.into()),
                }
            ),
            format!("{:?}", BackendCommand::AskAside(secret.into())),
            format!(
                "{:?}",
                BackendEvent::ContactReply {
                    contact: ContactId("u-1".into()),
                    text: secret.into(),
                }
            ),
            format!("{:?}", BackendCommand::SetGoal(Some(secret.into()))),
            format!(
                "{:?}",
                BackendCommand::ScheduleAdd {
                    when: ScheduleWhen::Every("1h".into()),
                    prompt: secret.into(),
                }
            ),
            format!(
                "{:?}",
                CommandReply {
                    text: secret.into(),
                    session: None,
                }
            ),
            format!(
                "{:?}",
                PendingMessages {
                    messages: vec![(1, secret.into(), secret.into())],
                    lost: false,
                }
            ),
        ];
        for shown in shown {
            assert!(!shown.contains("hunter2"), "{shown}");
        }
    }
}
