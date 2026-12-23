//! The audit trail's view of the agent (docs/audit-trail.md, "Agent actions"): the turns it
//! takes, the tools it calls, the requests a person answers, and the MCP calls that pass
//! through the tray. The bridge notes them here, as the protocol's own messages, and a
//! sender hands them to the server in batches. The ids of a turn also go onto the messages
//! it sends, so the trail can follow a request from one agent to the next.
//!
//! Nothing here blocks the bridge: notes go into a bounded buffer, and what does not fit is
//! counted and reported, not lost silently.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use push_proto::v1::agent_action::Event;
use push_sdk::agent_actions::{AgentAction, AgentProvenance, ClientVersions};
use push_sdk::{ConversationId, SdkError, SendCorrelation, UserId};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use uuid::Uuid;

use crate::actions::ActionResult;
use buffer::Buffer;
pub use events::{ActionNote, Decision, End};
use ids::Ids;
pub use ids::{TurnIds, TurnKey};
pub use mcp::McpRefused;
pub use sender::{Link, Sink};

mod buffer;
mod events;
mod ids;
mod mcp;
mod sender;

/// How long the bridge waits at its end to send what is left.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// The wait after a first failed batch; each failure doubles it up to the longest.
const RETRY_FIRST: Duration = Duration::from_secs(2);
const RETRY_LONGEST: Duration = Duration::from_secs(60);

/// The way to the trail of a messenger.
pub trait TrailLink {
    fn trail(&self) -> &Trail;
}

/// The trail of one bridge. Cheap to clone: the clones share it.
#[derive(Clone)]
pub struct Trail {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    wake: Arc<Notify>,
}

struct State {
    ids: Ids,
    buffer: Buffer,
    sink: Option<Arc<dyn Sink>>,
    versions: ClientVersions,
    /// The server does not take agent actions: nothing is kept.
    stopped: bool,
    /// The server said so, not the connection: stays until the connection is new.
    refused: bool,
    /// The next batch carries the versions: nothing was reported on this connection yet.
    needs_versions: bool,
    sender: Option<JoinHandle<()>>,
    /// After a failed batch, nothing is sent before this.
    not_before: Option<Instant>,
    /// How long the next failure makes the sender wait, when the server names no time.
    retry_wait: Duration,
    mcp_rate: mcp::Rate,
}

impl Default for Trail {
    fn default() -> Self {
        Self::new()
    }
}

impl Trail {
    pub fn new() -> Self {
        let versions = ClientVersions {
            bridge: events::label_of(env!("CARGO_PKG_VERSION")),
            tray: events::label_of(&std::env::var("PUSH_TRAY_VERSION").unwrap_or_default()),
            ..ClientVersions::default()
        };
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    ids: Ids::default(),
                    buffer: Buffer::default(),
                    sink: None,
                    versions,
                    stopped: false,
                    refused: false,
                    needs_versions: true,
                    sender: None,
                    not_before: None,
                    retry_wait: RETRY_FIRST,
                    mcp_rate: mcp::Rate::default(),
                }),
                wake: Arc::new(Notify::new()),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends what is kept to `sink` from now on, and stamps its sends with the turn's ids.
    pub fn attach(&self, sink: Arc<dyn Sink>) {
        self.set_sink(sink);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let task = runtime.spawn(sender::run(
                Arc::downgrade(&self.shared),
                self.shared.wake.clone(),
            ));
            self.lock().sender = Some(task);
        }
    }

    pub(super) fn set_sink(&self, sink: Arc<dyn Sink>) {
        self.lock().sink = Some(sink);
    }

    /// The backend the bridge drives, for the provenance of turns and the versions it
    /// reports.
    pub fn set_backend(&self, name: &str, version: Option<&str>) {
        let mut state = self.lock();
        let (name, version) = (
            events::label_of(name),
            events::label_of(version.unwrap_or_default()),
        );
        if state.versions.backend_name != name || state.versions.backend_version != version {
            state.versions.backend_name = name;
            state.versions.backend_version = version;
            state.needs_versions = true;
        }
    }

    /// `message` arrived in `conversation`: the next turn it prompts names it as its trigger.
    pub fn inbound(&self, conversation: ConversationId, message: Uuid) {
        self.lock().ids.inbound(conversation, message);
    }

    /// A turn starts. `prompted`: a message prompted it, so that message is its trigger.
    pub fn turn_started(
        &self,
        key: TurnKey,
        conversation: Option<ConversationId>,
        prompted: bool,
        at_ms: i64,
    ) {
        {
            let mut state = self.lock();
            let (ids, replaced) = state.ids.start(key, conversation, prompted, at_ms);
            if let Some(replaced) = replaced {
                let event = events::ended(End::Interrupted, replaced.error.as_deref());
                state.note(at_ms, Some((replaced.ids, replaced.conversation)), event);
            }
            let provenance = state.provenance();
            let event = events::started(provenance);
            state.note(at_ms, Some((ids, conversation)), event);
        }
        self.restamp();
        self.wake_if_full();
    }

    /// The running turn of `key` will end as failed, or timed out, with `code`.
    pub fn turn_error(&self, key: TurnKey, code: &str) {
        self.lock().ids.fail(key, &events::code_of(code));
    }

    /// The turn of `key` ended.
    pub fn turn_ended(&self, key: TurnKey, end: End, at_ms: i64) {
        {
            let mut state = self.lock();
            if let Some(turn) = state.ids.end(key, at_ms) {
                state.note_ended(turn, end, at_ms);
            }
        }
        self.restamp();
        self.wake_if_full();
    }

    /// Every running turn ended, for the same reason: the backend stopped, say.
    pub fn all_ended(&self, end: End, at_ms: i64) {
        {
            let mut state = self.lock();
            for turn in state.ids.end_all(at_ms) {
                state.note_ended(turn, end, at_ms);
            }
        }
        self.restamp();
        self.wake_if_full();
    }

    /// A tool call of the backend ended with `result`; it belongs to the running turn.
    pub fn tool_call(&self, note: ActionNote, result: &ActionResult, at_ms: i64) {
        let event = events::tool_call(note, result);
        let mut state = self.lock();
        let scope = state.current_scope();
        state.note(at_ms, scope, event);
        drop(state);
        self.wake_if_full();
    }

    /// A tool call recorded already ended otherwise: a second record of the same action. The
    /// turn it belongs to may be over, so it names none.
    pub fn tool_call_later(&self, note: ActionNote, result: &ActionResult, at_ms: i64) {
        let event = events::tool_call(note, result);
        self.lock().note(at_ms, None, event);
        self.wake_if_full();
    }

    /// A person answered a request of the backend, or it expired. `opened_ms`: when it was
    /// shown.
    pub fn permission(
        &self,
        request: &str,
        decision: Decision,
        approver: Option<UserId>,
        opened_ms: i64,
        at_ms: i64,
    ) {
        let event = events::permission(request, decision, approver, opened_ms);
        let mut state = self.lock();
        let scope = state.current_scope();
        state.note(at_ms, scope, event);
        drop(state);
        self.wake_if_full();
    }

    /// The loop guard paused the chat `conversation`.
    pub fn loop_paused(&self, conversation: ConversationId, reason: &str, at_ms: i64) {
        let event = events::loop_paused(reason);
        let mut state = self.lock();
        let scope = state.current_scope();
        state.note_in(at_ms, scope, Some(conversation), event);
        drop(state);
        self.wake_if_full();
    }

    /// The ids of the only running turn, as the sends of the agent carry them.
    pub fn correlation(&self) -> Option<SendCorrelation> {
        self.lock().ids.correlation()
    }

    /// The actions kept and not yet sent, oldest first.
    pub fn buffered(&self) -> Vec<AgentAction> {
        self.lock().buffer.waiting()
    }

    /// Stamps the sink with the ids of the running turn, or none.
    fn restamp(&self) {
        let (sink, correlation) = {
            let state = self.lock();
            (state.sink.clone(), state.ids.correlation())
        };
        if let Some(sink) = sink {
            sink.stamp(correlation);
        }
    }

    fn wake_if_full(&self) {
        if self.lock().buffer.is_full_batch() {
            self.shared.wake.notify_one();
        }
    }

    /// Sends what is left, for at most two seconds, and stops sending.
    pub async fn close(&self) {
        let (sink, task) = {
            let mut state = self.lock();
            (state.sink.clone(), state.sender.take())
        };
        if let Some(task) = task {
            task.abort();
        }
        let Some(sink) = sink else { return };
        let flushed = sender::flush_once(self, sink.as_ref());
        if tokio::time::timeout(CLOSE_WAIT, flushed).await.is_err() {
            tracing::warn!(event = "agent_actions_unsent");
        }
        sink.stamp(None);
    }
}

impl State {
    /// The ids and conversation of the only running turn.
    fn current_scope(&self) -> Option<(TurnIds, Option<ConversationId>)> {
        self.ids.current().map(|turn| (turn.ids, turn.conversation))
    }

    fn provenance(&self) -> AgentProvenance {
        AgentProvenance {
            backend_name: self.versions.backend_name.clone(),
            backend_version: self.versions.backend_version.clone(),
            model: String::new(),
            bridge_version: self.versions.bridge.clone(),
            tray_version: self.versions.tray.clone(),
        }
    }

    fn note_ended(&mut self, turn: ids::Active, end: End, at_ms: i64) {
        let event = events::ended(end, turn.error.as_deref());
        self.note(at_ms, Some((turn.ids, turn.conversation)), event);
    }

    /// Keeps an action of the turn `scope`, if the server takes agent actions.
    fn note(&mut self, at_ms: i64, scope: Option<(TurnIds, Option<ConversationId>)>, event: Event) {
        let conversation = scope.and_then(|(_, conversation)| conversation);
        self.note_in(at_ms, scope, conversation, event);
    }

    fn note_in(
        &mut self,
        at_ms: i64,
        scope: Option<(TurnIds, Option<ConversationId>)>,
        conversation: Option<ConversationId>,
        event: Event,
    ) {
        if self.stopped {
            return;
        }
        let ids = scope.map(|(ids, _)| ids);
        self.buffer.push(AgentAction {
            event_id: Uuid::now_v7().as_bytes().to_vec(),
            client_ts: at_ms.saturating_mul(1_000),
            correlation_id: ids.map_or_else(Vec::new, |ids| ids.correlation.as_bytes().to_vec()),
            turn_id: ids.map_or_else(Vec::new, |ids| ids.turn.as_bytes().to_vec()),
            trigger_message_id: ids
                .and_then(|ids| ids.trigger)
                .map_or_else(Vec::new, |trigger| trigger.as_bytes().to_vec()),
            conversation_id: events::conversation_bytes(conversation),
            event: Some(event),
        });
    }

    fn offline(&mut self) {
        self.needs_versions = true;
        self.refused = false;
    }

    fn declined(&mut self) {
        self.offline();
        self.stop();
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.buffer.clear();
    }

    fn offered(&mut self) {
        if self.stopped && !self.refused {
            self.stopped = false;
        }
    }

    fn next_batch(&mut self, arguments: bool) -> Option<push_sdk::agent_actions::RecordBatch> {
        if self.stopped {
            return None;
        }
        let versions = self.needs_versions.then(|| self.versions.clone());
        self.buffer.next_batch(arguments, versions)
    }

    fn answered(&mut self) {
        self.buffer.answered();
        self.needs_versions = false;
        self.not_before = None;
        self.retry_wait = RETRY_FIRST;
    }

    /// Whether a failed batch still makes the sender wait.
    fn waiting(&self) -> bool {
        self.not_before.is_some_and(|until| Instant::now() < until)
    }

    fn back_off(&mut self, error: &SdkError) {
        let named = match error {
            SdkError::Server {
                retry_after_s: Some(seconds),
                ..
            } => Some(Duration::from_secs(u64::from(*seconds))),
            _ => None,
        };
        let wait = named.unwrap_or(self.retry_wait).min(RETRY_LONGEST);
        self.not_before = Some(Instant::now() + wait);
        self.retry_wait = (self.retry_wait * 2).min(RETRY_LONGEST);
    }

    /// A batch failed: the server's word that it takes no agent actions stops the bridge;
    /// a failure worth another try keeps the batch; any other refusal drops it, counted.
    fn failed(&mut self, error: &SdkError) {
        match error.code() {
            "not_available" | "not_allowed" => {
                self.refused = true;
                self.stop();
            }
            _ if error.is_retryable() => self.back_off(error),
            _ => {
                // The batch is refused for good: what made it refuse is not sent again.
                self.needs_versions = false;
                self.buffer.rejected();
            }
        }
    }
}

#[cfg(test)]
mod sdk_tests;
#[cfg(test)]
mod tests;
