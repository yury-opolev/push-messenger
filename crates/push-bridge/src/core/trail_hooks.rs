//! What the core tells the audit trail (see [`crate::trail`]): turns, the backend's
//! actions, the requests a person answers and the loop guard's pauses. Each hook is one
//! call from where the core already reports the same thing to the control channel.

use push_sdk::{ConversationId, Message};

use super::contacts::ContactChat;
use super::{Core, OpenRequest};
use crate::actions::{Action, ActionResult};
use crate::backend::{Answer, BackendError, TurnSource};
use crate::cards::CardKind;
use crate::control::ControlHandle;
use crate::messenger::Messenger;
use crate::trail::{ActionNote, Decision, End, Trail, TurnKey};

#[cfg(test)]
mod tests;

/// What a person's answer decided.
pub(super) fn decision_of(answer: &Answer) -> Decision {
    match answer {
        Answer::Permission(true) | Answer::Plan(true) | Answer::Question(_) => Decision::Allowed,
        Answer::Permission(false) | Answer::Plan(false) | Answer::Decline => Decision::Denied,
    }
}

/// The name a request is recorded under; a question is an answer, not a permission.
fn permission_name(kind: &CardKind) -> Option<&'static str> {
    match kind {
        CardKind::Permission => Some("permission"),
        CardKind::Plan => Some("plan"),
        CardKind::Bypass => Some("bypass"),
        CardKind::Question { .. } => None,
    }
}

impl<M: Messenger> Core<M> {
    fn trail(&self) -> &Trail {
        crate::trail::TrailLink::trail(self.messenger.as_ref())
    }

    /// Takes the control channel's MCP records into the trail.
    pub(super) fn trail_control(&mut self, control: ControlHandle) {
        self.control = control.attach(self.trail());
    }

    /// The backend the bridge drives, for the provenance of its turns.
    pub(super) fn trail_backend(&self) {
        self.trail()
            .set_backend(&self.name, self.version.as_deref());
    }

    /// A message arrived: the turn it prompts names it as its trigger.
    pub(super) fn trail_inbound(&self, message: &Message) {
        if let Some(id) = message.message_id {
            self.trail().inbound(message.conversation_id, id.0);
        }
    }

    pub(super) fn trail_turn_started(&self, source: TurnSource) {
        let prompted = source == TurnSource::Prompt;
        self.trail().turn_started(
            TurnKey::Owner,
            Some(self.conversation),
            prompted,
            self.clock.now_ms(),
        );
    }

    pub(super) fn trail_turn_ended(&self, interrupted: bool) {
        let end = if interrupted {
            End::Interrupted
        } else {
            End::Finished
        };
        self.trail()
            .turn_ended(TurnKey::Owner, end, self.clock.now_ms());
    }

    /// The bridge cut the running turn off (a restart, an upgrade).
    pub(super) fn trail_turn_cut(&self) {
        self.trail()
            .turn_ended(TurnKey::Owner, End::Cancelled, self.clock.now_ms());
    }

    /// The backend process stopped: its turns failed.
    pub(super) fn trail_exited(&self) {
        self.trail().all_ended(End::Exited, self.clock.now_ms());
    }

    /// A call into the backend failed: the running turn will end as failed, or timed out,
    /// with the backend's error code (never its message).
    pub(super) fn trail_backend_failed(&self, error: &BackendError) {
        self.trail().turn_error(TurnKey::Owner, &error.code);
    }

    /// The backend gave a contact's text a session of its own: a turn for the contact's chat.
    pub(super) fn trail_contact_started(&self, chat: &ContactChat) {
        if let Some(conversation) = chat.direct() {
            self.trail().turn_started(
                TurnKey::Contact(conversation),
                Some(conversation),
                true,
                self.clock.now_ms(),
            );
        }
    }

    pub(super) fn trail_contact_ended(&self, chat: &ContactChat, error: Option<&BackendError>) {
        let Some(conversation) = chat.direct() else {
            return;
        };
        let key = TurnKey::Contact(conversation);
        if let Some(error) = error {
            self.trail().turn_error(key, &error.code);
        }
        self.trail()
            .turn_ended(key, End::Finished, self.clock.now_ms());
    }

    /// An error the backend reported: noted in the running reply (else said as a reply),
    /// and the running turn fails.
    pub(super) fn backend_error(&mut self, message: &str) {
        self.trail().turn_error(TurnKey::Owner, "backend_error");
        match &mut self.turn {
            Some(turn) => turn.renderer.note(message),
            None => self.reply(message),
        }
    }

    /// The backend's action starts. An image's path is recorded only inside the roots.
    pub(super) fn trail_note(&self, action: &Action) -> ActionNote {
        let image = match action {
            Action::SendImage { path, .. } | Action::SendFile { path, .. } => {
                Some(self.image_path_shown(path))
            }
            _ => None,
        };
        ActionNote::of(action, image)
    }

    fn image_path_shown(&self, path: &str) -> String {
        let inside = crate::images::inside_roots(path, &self.folder, &self.options.roots);
        match inside {
            Some(_) => path.to_owned(),
            None => "[outside roots]".to_owned(),
        }
    }

    /// The backend's action ended with `result`.
    pub(super) fn trail_action(&self, note: ActionNote, result: &ActionResult) {
        self.trail().tool_call(note, result, self.clock.now_ms());
    }

    /// The server refused, with `result`, what the backend was told is queued.
    pub(super) fn trail_action_later(&self, note: ActionNote, result: &ActionResult) {
        let now = self.clock.now_ms();
        self.trail().tool_call_later(note, result, now);
    }

    /// A request of the backend closed: a person answered it, it expired, or it was
    /// declined with the turn.
    pub(super) fn trail_request_closed(
        &self,
        request: &OpenRequest,
        outcome: &str,
        decision: Decision,
    ) {
        let Some(name) = permission_name(&request.kind) else {
            return;
        };
        let now = self.clock.now_ms();
        let waited = i64::try_from(request.opened.elapsed().as_millis()).unwrap_or(i64::MAX);
        let approver = (outcome == "answered").then_some(self.owner);
        self.trail()
            .permission(name, decision, approver, now.saturating_sub(waited), now);
    }

    /// The loop guard paused the chat `conversation`.
    pub(super) fn trail_loop_paused(&self, conversation: ConversationId) {
        self.trail()
            .loop_paused(conversation, "turn_limit", self.clock.now_ms());
    }

    /// The bridge stops: what the trail still holds is sent, for a moment.
    pub(super) async fn trail_closed(&self) {
        self.trail().close().await;
    }
}
