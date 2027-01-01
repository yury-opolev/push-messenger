//! The agent's requests as cards: posting them, settling them with the owner's answer,
//! and their deadlines.

use push_bridge_control::{CardState, PeekKind};
use push_sdk::{ClientMsgId, OpenCard};
use tokio::time::Instant;

use super::trail_hooks::decision_of;
use super::{Core, Input};
use crate::backend::{Answer, BackendEvent, BackendRequest, RequestKind, Responder};
use crate::cards::{self, CardKind, CardPlan, TypedOutcome};
use crate::messenger::Messenger;
use crate::trail::Decision;

const IN_TERMINAL: &str = "Answered in the terminal.";
const CLOSED: &str = "Not answered here: the session was closed or disconnected.";
const SKIPPED: &str = "No answer; skipped";
const CANCELLED: &str = "Turning approvals off was cancelled: the session changed.";

mod closing;

/// A request waiting for the owner: a backend's (with its responder) or `/mode bypass`'s.
pub(super) struct OpenRequest {
    pub(super) kind: CardKind,
    /// `None` for `/mode bypass`, which the core answers itself.
    pub(super) responder: Option<Responder>,
    /// The card; `None` for a question shown as text only.
    pub(super) card: Option<ClientMsgId>,
    /// The message that asks: the card, or the last page of the text.
    asks: Option<ClientMsgId>,
    /// Where the server has it: only a later text answers it.
    seq: Option<i64>,
    pub(super) deadline: Instant,
    /// When the card was posted: only an utterance begun after it answers it.
    pub(super) opened: Instant,
    pub(super) waiting_label: String,
    /// The card's title as shown (a voice answer keeps it).
    pub(super) title: String,
    /// What a call says about the request.
    pub(super) spoken: String,
    /// The bridge called the owner about it (`notify_by_call`): at most once.
    pub(super) notified: bool,
}

impl<M: Messenger> Core<M> {
    /// Sets the peek's state of `card` (if any).
    pub(super) fn peek_card(&self, card: Option<ClientMsgId>, state: CardState) {
        if let Some(card) = card {
            self.control.record(|ring| {
                ring.card_state(card, state);
            });
        }
    }

    /// Shows the backend's request to the owner.
    pub(super) async fn ask_owner(&mut self, request: BackendRequest) {
        let BackendRequest { kind, responder } = request;
        let plan = match &kind {
            RequestKind::Permission { tool, preview } => {
                cards::permission_card(&self.name, tool, preview, &self.folder)
            }
            RequestKind::Question {
                question,
                options,
                multi_select,
                allow_free_text,
            } => cards::question_card(question, options, *multi_select, *allow_free_text),
            RequestKind::Plan { plan } => cards::plan_card(plan),
        };
        tracing::info!(event = "request_opened", kind = ?plan.kind);
        self.post_card(plan, Some(responder)).await;
    }

    /// Posts the card and its follow-ups and waits for the owner; `responder` is `None`
    /// for `/mode bypass`.
    pub(super) async fn post_card(&mut self, plan: CardPlan, responder: Option<Responder>) {
        // The reply so far gets its final state first, so the card follows what led to
        // it and what comes after the owner's answer goes into a new reply below it.
        self.seal_turn();
        let card = match &plan.card {
            Some(body) => match self.messenger.send_rich(self.conversation, body) {
                Ok(id) => {
                    let time = self.clock.now_ms();
                    self.control
                        .record(|ring| ring.sent(time, Some(id), body, PeekKind::Reply));
                    Some(id)
                }
                Err(error) => {
                    tracing::warn!(event = "card_refused", code = error.code());
                    if let Some(responder) = responder {
                        responder.answer(Answer::Decline);
                    }
                    self.card_not_shown(error.code());
                    return;
                }
            },
            None => None,
        };
        let follow_ups = plan.follow_ups.iter().map(|body| self.send_rich(body));
        let asks = card.or(follow_ups.fold(None, |_, id| id));
        if let Some(id) = card {
            self.open_card(id, &plan);
        }
        let waiting_label = match plan.kind {
            CardKind::Question { .. } => self.labels.question.clone(),
            _ => plan.waiting_label.to_owned(),
        };
        self.open.push(OpenRequest {
            kind: plan.kind,
            responder,
            card,
            asks,
            seq: None,
            deadline: Instant::now() + self.answer_timeout,
            opened: Instant::now(),
            waiting_label,
            title: plan.title,
            spoken: plan.spoken,
            notified: false,
        });
        if let Some(request) = self.open.last() {
            self.request_opened(&request.kind);
        }
        // A call hears the oldest open card only: a voice answer goes to it.
        if let [request] = self.open.as_slice() {
            let spoken = request.spoken.clone();
            self.speak_card(&spoken);
        }
        self.update_activity(false).await;
    }

    /// From now on the owner can answer the card `id`.
    fn open_card(&mut self, id: ClientMsgId, plan: &CardPlan) {
        let timeout_ms = i64::try_from(self.answer_timeout.as_millis()).unwrap_or(i64::MAX);
        self.cards.open(OpenCard {
            conversation: self.conversation,
            client_msg_id: id,
            message_id: None,
            owner: self.owner,
            offered: plan.offered.clone(),
            max_values: plan.max_values,
            deadline_ms: self.clock.now_ms().saturating_add(timeout_ms),
        });
    }

    /// The owner answered `request` (removed from the open list already).
    pub(super) async fn settle(&mut self, request: OpenRequest, answer: Answer) {
        self.close_card(&request, CardState::Answered, None);
        self.request_closed(&request, "answered", decision_of(&answer));
        match request.responder {
            Some(responder) => responder.answer(answer),
            None if answer == Answer::Permission(true) => {
                self.turn_approvals_off();
            }
            None => self.reply("Approvals stay on."),
        }
        // A text may have waited for the answer, and no turn that sends it runs.
        self.send_queued();
        self.update_activity(false).await;
    }

    /// The owner's text answers the oldest open request, if it can. What is left goes to the agent:
    /// no text vanishes because a card is open. One that was written before the owner can have
    /// seen the request answers nothing.
    pub(super) async fn typed_answer(&mut self, input: Input) -> Option<Input> {
        let Some(request) = self.open.first() else {
            return Some(input);
        };
        if !self
            .reads
            .can_answer(request.seq, self.conversation, &input.seqs)
        {
            return Some(input);
        }
        let kind = request.kind.clone();
        if input.text.trim().is_empty() {
            return self.not_an_answer(&kind, input);
        }
        let is_word = cards::is_yes_or_no(&input.text);
        let is_approval = matches!(kind, CardKind::Permission | CardKind::Plan);
        if self.backend.asks_elsewhere() && is_approval && !is_word {
            // The terminal still asks, and nothing waits here.
            return Some(input);
        }
        let TypedOutcome::Answer(answer) = cards::answer_from_text(&kind, &input.text) else {
            return self.not_an_answer(&kind, input);
        };
        let request = self.open.remove(0);
        tracing::info!(event = "card_answered_by_text");
        self.close_card(&request, CardState::Answered, Some("Answered in the chat."));
        self.settle(request, answer).await;
        if is_word || matches!(kind, CardKind::Question { .. }) {
            self.owner_read(&input.seqs);
            return None;
        }
        // It rejected the request, and it may say what to do instead.
        Some(input)
    }

    /// `input` answers no question. Where the turn waits for the answer, the text waits too.
    fn not_an_answer(&mut self, kind: &CardKind, input: Input) -> Option<Input> {
        let hint = match cards::answer_from_text(kind, "") {
            TypedOutcome::Retry(hint) => hint,
            TypedOutcome::Answer(_) => "Answer the card first",
        };
        if input.text.trim().is_empty() && input.images.is_empty() {
            self.reply(hint);
            self.owner_read(&input.seqs);
            return None;
        }
        if self.backend.asks_elsewhere() {
            return Some(input);
        }
        self.reply(&format!("{hint}. Your text waits until then."));
        self.queue(input);
        None
    }

    /// What happened in the session's own window.
    pub(super) fn on_window(&mut self, event: BackendEvent) {
        match event {
            BackendEvent::Note(text) => self.show_note(&text),
            BackendEvent::ApprovalsChanged { mode, has_goal } => self.changed_there(mode, has_goal),
            _ => {}
        }
    }

    /// The reply so far ends above what happened in the session's own window.
    pub(super) fn show_note(&mut self, text: &str) {
        self.seal_turn();
        self.reply(text);
    }

    /// Closes the requests that were settled elsewhere ([`Backend::asks_elsewhere`]).
    pub(super) fn close_withdrawn_requests(&mut self) {
        if !self.backend.asks_elsewhere() {
            return;
        }
        let is_withdrawn = |request: &mut OpenRequest| {
            let responder = request.responder.as_ref();
            responder.is_some_and(Responder::is_withdrawn)
        };
        let closed: Vec<_> = self.open.extract_if(.., is_withdrawn).collect();
        // A program that is gone withdrew them all, and nobody answered.
        let said = if self.backend.is_program_closed() {
            CLOSED
        } else {
            IN_TERMINAL
        };
        for request in closed {
            tracing::info!(event = "card_withdrawn", kind = ?request.kind);
            self.close_card(&request, CardState::Expired, Some(said));
            self.request_closed(&request, "withdrawn", Decision::Expired);
            if request.card.is_none() && self.backend.is_attached() {
                self.reply(said);
            }
        }
    }

    /// Requests past their deadline get their timeout answer and "No answer; skipped".
    pub(super) async fn expire_requests(&mut self) {
        self.close_withdrawn_requests();
        let now = Instant::now();
        if self.open.iter().all(|request| request.deadline > now) {
            return;
        }
        let (expired, open): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|request| request.deadline <= now);
        self.open = open;
        for request in expired {
            tracing::info!(event = "card_expired", kind = ?request.kind);
            self.close_card(&request, CardState::Expired, Some(SKIPPED));
            self.request_closed(&request, "expired", Decision::Expired);
            let answer = cards::timeout_answer(&request.kind);
            if let (Some(responder), Some(answer)) = (request.responder, answer) {
                responder.answer(answer);
            }
            self.reply(SKIPPED);
        }
        self.update_activity(false).await;
    }

    /// Closes the backend's open requests locally (the backend declined them already)
    /// and says why once.
    pub(super) fn close_backend_requests(&mut self, why: &str) {
        // Its program says which requests are gone.
        if self.backend.is_attached() {
            return;
        }
        self.contacts.checks.clear();
        let (closed, open): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|request| request.kind != CardKind::Bypass);
        self.open = open;
        if closed.is_empty() {
            return;
        }
        for request in closed {
            self.close_card(&request, CardState::Declined, Some(why));
            self.request_closed(&request, "declined", Decision::Denied);
        }
        self.reply(why);
    }

    /// The bridge ends: its cards close. A request of an attached session stays open there.
    pub(super) fn close_requests_at_end(&mut self) {
        let open = std::mem::take(&mut self.open);
        let is_attached = self.backend.is_attached();
        let said = if self.backend.is_program_closed() {
            CLOSED
        } else if is_attached {
            "Still open in the terminal."
        } else {
            "Declined: the bridge was stopped."
        };
        for request in &open {
            if is_attached {
                self.close_card(request, CardState::Expired, Some(said));
                self.request_closed(request, "expired", Decision::Expired);
            } else {
                self.close_card(request, CardState::Declined, Some(said));
                self.request_closed(request, "declined", Decision::Denied);
            }
        }
        if !open.is_empty() {
            drop(open);
            self.reply(said);
        }
    }

    /// The owner cannot answer: the card did not reach the chat.
    pub(super) fn card_not_shown(&self, code: &str) {
        self.reply(&if self.backend.is_attached() {
            format!("Could not show the card ({code}). Answer in the terminal.")
        } else {
            format!("Could not show the card ({code}); the request was declined.")
        });
    }

    /// Closes an open `/mode bypass` card without turning approvals off: it was for the
    /// session that just ended.
    pub(super) fn cancel_bypass_request(&mut self) {
        let (closed, open): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|request| request.kind == CardKind::Bypass);
        self.open = open;
        if closed.is_empty() {
            return;
        }
        for request in closed {
            self.close_card(&request, CardState::Declined, Some(CANCELLED));
            self.request_closed(&request, "declined", Decision::Denied);
        }
        self.reply(CANCELLED);
    }
}

#[cfg(test)]
mod tests;
