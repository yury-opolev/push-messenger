//! The channel's server: an MCP server on standard input and output that Claude Code
//! starts. It answers from the first line on, also while the bridge still signs in, and
//! it lives as long as the session, also when the bridge cannot run.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};

use super::gate::{self, Guest, ToolUse};
use super::messages::{
    self, PermissionParams, ReplyArguments, Sender, SessionState, StateArguments, ToolCall,
};
use crate::actions::Action;
use crate::config::OwnAgentTools;
use crate::tools::endpoint::ActionSink;
use crate::tools::mcp::{
    INVALID_PARAMS, MAX_INPUT, METHOD_NOT_FOUND, error, result, tool_result, tool_text,
};
use crate::tools::{Line, next_line};

/// Claude Code says that it is idle a moment before it takes the next message.
const SETTLE: Duration = Duration::from_secs(1);
/// Without hooks, Claude counts as idle this long after its final reply.
const IDLE_AFTER_REPLY: Duration = Duration::from_secs(10);

/// A contact's message starts Claude's work within this time: the hook says so.
const GUEST_STARTS: Duration = Duration::from_secs(15);

const NOT_CONNECTED: &str = "push-messenger is not connected yet; try again in a moment.";

/// What the session tells the bridge.
#[derive(Debug, PartialEq, Eq)]
pub enum FromClaude {
    /// A message for the owner; `more`: Claude is still working.
    Reply { text: String, more: bool },
    /// May a tool run?
    Permission(PermissionQuestion),
    /// Claude finished what it was doing; `text` is the last it wrote in the terminal.
    Idle { text: Option<String> },
}

/// A tool that waits for an answer, by [`Channel::answer_permission`].
#[derive(Debug, PartialEq, Eq)]
pub struct PermissionQuestion {
    pub id: String,
    pub tool: String,
    pub preview: String,
}

/// Whether the session takes a message now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Claude Code has not finished connecting.
    Starting,
    Idle,
    /// Claude works; each busy time has its own number.
    Busy(u64),
    /// The session ended.
    Closed,
}

#[derive(Default)]
struct State {
    listener: Option<mpsc::UnboundedSender<FromClaude>>,
    /// Why the bridge does not run.
    failure: Option<String>,
    version: Option<String>,
    has_hooks: bool,
    busy_times: u64,
    /// The session's folder, when its hooks ask before each tool.
    project: Option<PathBuf>,
    own_agent_tools: OwnAgentTools,
    guest: Option<GuestTurn>,
}

/// The time that Claude works on a contact's message.
struct GuestTurn {
    guest: Guest,
    /// What only this message holds.
    mark: String,
    /// The hook said that Claude works on it. Until then a hook may be about other work.
    has_begun: bool,
    /// What Claude works on now is this message, and no other one that came late.
    is_current: bool,
}

struct Shared {
    lines: mpsc::UnboundedSender<Value>,
    phase: watch::Sender<Phase>,
    state: Mutex<State>,
    actions: ActionSink,
}

/// The way to the session; clones share it.
#[derive(Clone)]
pub struct Channel(Arc<Shared>);

impl Channel {
    /// Serves the Claude Code session on this process's standard input and output.
    pub fn stdio() -> Self {
        Self::serve(tokio::io::stdin(), tokio::io::stdout())
    }

    /// Serves one session on `input` and `output` until `input` ends.
    pub fn serve<R, W>(input: R, output: W) -> Self
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let (lines, outgoing) = mpsc::unbounded_channel();
        let channel = Self(Arc::new(Shared {
            lines,
            phase: watch::Sender::new(Phase::Starting),
            state: Mutex::default(),
            actions: ActionSink::new(),
        }));
        tokio::spawn(write_lines(outgoing, output));
        let reading = channel.clone();
        tokio::spawn(async move {
            if let Err(error) = reading.read(input).await {
                tracing::warn!(event = "claude_channel_broken", kind = ?error.kind());
            }
            tracing::info!(event = "claude_session_ended");
            reading.0.phase.send_replace(Phase::Closed);
        });
        channel
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, message: Value) {
        let _ = self.0.lines.send(message);
    }

    /// From now on the session's messages go to the returned receiver.
    pub fn listen(&self) -> mpsc::UnboundedReceiver<FromClaude> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.state().listener = Some(sender);
        receiver
    }

    /// Where Claude's messages to others go.
    pub fn actions(&self) -> &ActionSink {
        &self.0.actions
    }

    /// The session's hooks ask before each tool ([`gate`]); it works in `project`.
    pub fn set_gated(&self, project: PathBuf) {
        self.state().project = Some(project);
    }

    /// Who decides about the tools for the owner's own agents. It is told once, when the
    /// session starts: a change of the file does not reach a running session. A session that
    /// runs commands freely can still change the file for the next one.
    pub fn set_own_agent_tools(&self, setting: OwnAgentTools) {
        self.state().own_agent_tools = setting;
    }

    /// The setting that this session started with.
    pub fn own_agent_tools(&self) -> OwnAgentTools {
        self.state().own_agent_tools
    }

    /// Whether a contact's message can be given to Claude safely.
    pub fn is_gated(&self) -> bool {
        self.state().project.is_some()
    }

    /// The contact whose message Claude works on.
    pub fn guest(&self) -> Option<Guest> {
        let state = self.state();
        state.guest.as_ref().map(|turn| turn.guest.clone())
    }

    /// Claude Code's version, once it has said it.
    pub fn version(&self) -> Option<String> {
        self.state().version.clone()
    }

    /// Resolves when the session has ended.
    pub async fn closed(&self) {
        let mut phase = self.0.phase.subscribe();
        let _ = phase.wait_for(|phase| *phase == Phase::Closed).await;
    }

    /// Resolves when Claude takes a message as the next thing to do.
    pub async fn idle(&self) {
        let mut phase = self.0.phase.subscribe();
        loop {
            let _ = phase.wait_for(|phase| *phase == Phase::Idle).await;
            tokio::time::sleep(SETTLE).await;
            if *phase.borrow_and_update() == Phase::Idle {
                return;
            }
        }
    }

    /// Gives Claude the owner's text; Claude is busy from now on.
    pub fn push_owner_text(&self, text: &str, recorded: bool) {
        self.set_busy();
        self.send(messages::message(text, Sender::Owner, recorded));
    }

    /// Gives Claude a contact's message, framed; `mark` is in no other text. Until Claude is
    /// done with it, its tools are the `guest`'s ([`gate`]).
    pub fn push_contact_text(&self, framed: &str, mark: &str, guest: Guest) {
        self.set_busy();
        self.state().guest = Some(GuestTurn {
            guest,
            mark: mark.to_owned(),
            has_begun: false,
            is_current: false,
        });
        self.send(messages::message(framed, Sender::Contact, false));
        let (channel, mark) = (self.clone(), mark.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(GUEST_STARTS).await;
            channel.check_hooks(&mark);
        });
    }

    /// No hook ever spoke, so none asks before a tool: no more contacts in this session.
    fn check_hooks(&self, mark: &str) {
        if self.state().has_hooks || !self.is_waiting_for(mark) {
            return;
        }
        tracing::error!(event = "claude_hooks_missing");
        self.state().project = None;
        self.end_guest_turn(None);
    }

    /// The message with `mark` was pushed, and no hook has spoken of it yet.
    fn is_waiting_for(&self, mark: &str) -> bool {
        let state = self.state();
        let turn = state.guest.as_ref();
        turn.is_some_and(|turn| turn.mark == mark && !turn.has_begun)
    }

    /// Answers a [`PermissionQuestion`]. Claude Code ignores an answer that comes after
    /// the one given in the terminal.
    pub fn answer_permission(&self, id: &str, allowed: bool) {
        self.send(messages::permission_answer(id, allowed));
    }

    /// The bridge cannot run: the session hears why, and so does each later reply.
    pub async fn fail(&self, reason: &str) {
        let note = format!("push-messenger is not connected: {reason}");
        self.state().failure = Some(note.clone());
        tokio::select! {
            () = self.idle() => self.send(messages::message(&note, Sender::Bridge, false)),
            () = self.closed() => {}
        }
    }

    /// A hook of the session says what Claude does.
    fn on_hook(&self, said: &StateArguments) {
        self.state().has_hooks = true;
        match said.state {
            SessionState::Busy => {
                if let Some(turn) = &mut self.state().guest {
                    turn.is_current = said.prompt.contains(&turn.mark);
                    turn.has_begun |= turn.is_current;
                }
                self.set_busy();
            }
            SessionState::Idle => self.on_idle(said.last_text()),
        }
    }

    /// Claude is done. A contact's message that it has not begun may still be on its way,
    /// or was part of the work that ended: a little later it was.
    fn on_idle(&self, text: Option<String>) {
        let waiting = {
            let state = self.state();
            let turn = state.guest.as_ref().filter(|turn| !turn.has_begun);
            turn.map(|turn| turn.mark.clone())
        };
        let Some(mark) = waiting else {
            return self.end_guest_turn(text);
        };
        let channel = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(IDLE_AFTER_REPLY).await;
            if channel.is_waiting_for(&mark) {
                channel.end_guest_turn(text);
            }
        });
    }

    /// Claude is idle, and works for no contact any more.
    fn end_guest_turn(&self, text: Option<String>) {
        self.state().guest = None;
        if !self.forward(FromClaude::Idle { text }) {
            self.set_idle();
        }
    }

    /// The hook's answer before Claude uses a tool.
    fn before_tool(&self, tool: &ToolUse) -> Value {
        let state = self.state();
        let turn = state.guest.as_ref();
        let guest = turn.map(|turn| &turn.guest);
        // Until Claude begins with the message, the tool may be for somebody else's.
        let own_agents = match turn {
            Some(turn) if turn.is_current => state.own_agent_tools,
            _ => OwnAgentTools::Ask,
        };
        let project = state.project.clone().unwrap_or_default();
        let verdict = gate::verdict(tool, guest, &project, own_agents);
        tool_text(&gate::hook_output(verdict, guest).to_string(), false)
    }

    /// Runs Claude's `action` and answers the call `id` with its result.
    fn act(&self, id: Value, action: Action) {
        let channel = self.clone();
        tokio::spawn(async move {
            let done = channel.0.actions.run(action).await;
            channel.send(result(id, tool_result(&done)));
        });
    }

    /// Claude counts as idle from now on; the listener calls it for
    /// [`FromClaude::Idle`], after it ended its turn.
    pub fn set_idle(&self) {
        self.change_phase(|phase| matches!(phase, Phase::Busy(_)), Phase::Idle);
    }

    fn set_busy(&self) {
        let number = {
            let mut state = self.state();
            state.busy_times += 1;
            state.busy_times
        };
        self.change_phase(|phase| phase != Phase::Closed, Phase::Busy(number));
    }

    fn change_phase(&self, from: impl FnOnce(Phase) -> bool, to: Phase) {
        self.0.phase.send_if_modified(|phase| {
            let changes = from(*phase);
            if changes {
                *phase = to;
            }
            changes
        });
    }

    /// Without hooks nothing says when Claude is done: the final reply does, a little
    /// later, unless something else began meanwhile.
    fn idle_after_reply(&self) {
        if self.state().has_hooks {
            return;
        }
        let now = *self.0.phase.borrow();
        let channel = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(IDLE_AFTER_REPLY).await;
            channel.change_phase(|phase| phase == now && phase != Phase::Closed, Phase::Idle);
        });
    }

    /// Whether someone took `message`.
    fn forward(&self, message: FromClaude) -> bool {
        self.state()
            .listener
            .as_ref()
            .is_some_and(|listener| listener.send(message).is_ok())
    }

    async fn read<R: AsyncRead + Unpin>(&self, input: R) -> io::Result<()> {
        let mut reader = BufReader::new(input);
        while let Some(line) = next_line(&mut reader, MAX_INPUT).await? {
            let Line::Text(text) = line else {
                return Err(io::ErrorKind::InvalidData.into());
            };
            if let Ok(message) = serde_json::from_str::<Value>(&text) {
                self.on_message(&message);
            }
        }
        Ok(())
    }

    fn on_message(&self, message: &Value) {
        let Some(method) = message["method"].as_str() else {
            return;
        };
        let params = &message["params"];
        match message.get("id") {
            Some(id) => {
                if let Some(answer) = self.answer(id.clone(), method, params) {
                    self.send(answer);
                }
            }
            None => self.on_notification(method, params),
        }
    }

    /// The answer to a request; `None` when it comes later.
    fn answer(&self, id: Value, method: &str, params: &Value) -> Option<Value> {
        Some(match method {
            "initialize" => {
                self.state().version = params["clientInfo"]["version"].as_str().map(str::to_owned);
                result(id, messages::initialized(params))
            }
            "ping" => result(id, json!({})),
            "tools/list" => result(id, messages::tools()),
            "tools/call" => return self.call(id, params),
            _ => error(id, METHOD_NOT_FOUND, "method not found"),
        })
    }

    /// The answer to a tool call; `None` when it comes later.
    fn call(&self, id: Value, params: &Value) -> Option<Value> {
        let answer = match messages::tool_call(params) {
            Ok(ToolCall::Reply(reply)) => self.reply(reply),
            Ok(ToolCall::State(said)) => {
                self.on_hook(&said);
                // No text: Claude Code may show a hook's text to Claude.
                json!({ "content": [] })
            }
            Ok(ToolCall::Gate(tool)) => self.before_tool(&tool),
            Ok(ToolCall::Action(Ok(action))) => {
                self.act(id, action);
                return None;
            }
            Ok(ToolCall::Action(Err(problem))) => tool_text(&problem, true),
            Err(problem) => return Some(error(id, INVALID_PARAMS, &problem)),
        };
        Some(result(id, answer))
    }

    fn reply(&self, reply: ReplyArguments) -> Value {
        let ReplyArguments { text, more } = reply;
        if let Some(failure) = self.state().failure.clone() {
            return tool_text(&failure, true);
        }
        if !self.forward(FromClaude::Reply { text, more }) {
            return tool_text(NOT_CONNECTED, true);
        }
        if !more {
            self.idle_after_reply();
        }
        tool_text("sent", false)
    }

    fn on_notification(&self, method: &str, params: &Value) {
        match method {
            "notifications/initialized" => {
                tracing::info!(event = "claude_session_started");
                self.change_phase(|phase| phase == Phase::Starting, Phase::Idle);
            }
            messages::PERMISSION_REQUEST => self.on_permission(params),
            _ => {}
        }
    }

    fn on_permission(&self, params: &Value) {
        let Ok(params) = serde_json::from_value::<PermissionParams>(params.clone()) else {
            tracing::warn!(event = "claude_permission_unreadable");
            return;
        };
        // Nobody to ask: the question stays open in the terminal.
        self.forward(FromClaude::Permission(PermissionQuestion {
            preview: params.preview(),
            id: params.request_id,
            tool: params.tool_name,
        }));
    }
}

async fn write_lines<W: AsyncWrite + Unpin>(
    mut outgoing: mpsc::UnboundedReceiver<Value>,
    mut output: W,
) {
    while let Some(message) = outgoing.recv().await {
        let line = format!("{message}\n");
        if output.write_all(line.as_bytes()).await.is_err() || output.flush().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
#[path = "channel_tests.rs"]
mod tests;
