//! The agent's requests as cards: posting them, settling them with the owner's answer,
//! and their deadlines.

use push_bridge_control::{CardState, PeekKind};
use push_sdk::{ClientMsgId, OpenCard};
use tokio::time::Instant;

use super::trail_hooks::decision_of;
use super::{Core, OpenRequest};
use crate::backend::{Answer, BackendEvent, BackendRequest, RequestKind, Responder};
use crate::cards::{self, CardKind, CardPlan};
use crate::messenger::Messenger;
use crate::trail::Decision;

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
        for body in &plan.follow_ups {
            self.send_rich(body);
        }
        if let Some(id) = card {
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
        let waiting_label = match plan.kind {
            CardKind::Question { .. } => self.labels.question.clone(),
            _ => plan.waiting_label.to_owned(),
        };
        self.open.push(OpenRequest {
            kind: plan.kind,
            responder,
            card,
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

    /// The owner answered `request` (removed from the open list already).
    pub(super) async fn settle(&mut self, request: OpenRequest, answer: Answer) {
        if let Some(card) = request.card {
            self.cards.close(card);
        }
        self.peek_card(request.card, CardState::Answered);
        self.request_closed(&request, "answered", decision_of(&answer));
        match request.responder {
            Some(responder) => responder.answer(answer),
            None if answer == Answer::Permission(true) => {
                self.turn_approvals_off();
            }
            None => self.reply("Approvals stay on."),
        }
        self.update_activity(false).await;
    }

    /// Whether the owner's `text` is for the open request rather than for the agent.
    pub(super) fn is_typed_answer(&self, kind: &CardKind, text: &str) -> bool {
        !self.backend.asks_elsewhere() || *kind != CardKind::Permission || cards::is_yes_or_no(text)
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
        for request in closed {
            tracing::info!(event = "card_withdrawn", kind = ?request.kind);
            if let Some(card) = request.card {
                self.cards.close(card);
            }
            self.peek_card(request.card, CardState::Expired);
            self.request_closed(&request, "withdrawn", Decision::Expired);
            if self.backend.is_attached() {
                self.reply("Answered in the terminal.");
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
            if let Some(card) = request.card {
                self.cards.close(card);
            }
            self.peek_card(request.card, CardState::Expired);
            self.request_closed(&request, "expired", Decision::Expired);
            let answer = cards::timeout_answer(&request.kind);
            if let (Some(responder), Some(answer)) = (request.responder, answer) {
                responder.answer(answer);
            }
            self.reply("No answer; skipped");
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
            if let Some(card) = request.card {
                self.cards.close(card);
            }
            self.peek_card(request.card, CardState::Declined);
            self.request_closed(&request, "declined", Decision::Denied);
        }
        self.reply(why);
    }

    /// The bridge ends: its cards close. A request of an attached session stays open there.
    pub(super) fn close_requests_at_end(&mut self) {
        let open = std::mem::take(&mut self.open);
        let is_attached = self.backend.is_attached();
        for request in &open {
            if let Some(card) = request.card {
                self.cards.close(card);
            }
            if is_attached {
                self.peek_card(request.card, CardState::Expired);
                self.request_closed(request, "expired", Decision::Expired);
            } else {
                self.peek_card(request.card, CardState::Declined);
                self.request_closed(request, "declined", Decision::Denied);
            }
        }
        if !open.is_empty() {
            drop(open);
            self.reply(if is_attached {
                "Still open in the terminal."
            } else {
                "Declined: the bridge was stopped."
            });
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
            if let Some(card) = request.card {
                self.cards.close(card);
            }
            self.peek_card(request.card, CardState::Declined);
            self.request_closed(&request, "declined", Decision::Denied);
        }
        self.reply("Turning approvals off was cancelled: the session changed.");
    }
}
