//! Messenger events: the owner gate, the owner's texts and card answers, sends the
//! server refused, and the connection.

use push_bridge_control::CardState;
use std::future::Future;
use std::task::{Context, Waker};
use std::time::Duration;

use push_sdk::{
    CardCheck, ClientMsgId, ConnectionState, ConversationId, Event, Message, MessageKind, SdkError,
    UserId,
};
use tokio::time::Instant;

use super::inbound::Early;
use super::{BridgeError, Core, Input, Internal, PRIVATE, retry_delay};
use crate::backend::{
    Answer, BackendError, Capability, ErrorKind, STEERING_IMAGES_UNSUPPORTED, SteerOutcome,
};
use crate::cards;
use crate::commands::{self, Command};
use crate::images::{self, MAX_QUEUED_IMAGES};
use crate::mask::cap;
use crate::messenger::Messenger;
use crate::trail::Decision;

/// Characters of an undelivered text quoted back to the owner.
const UNDELIVERED_SHOWN: usize = 500;
/// Coda's refusals of a steer's images (serve protocol, image steering): its queue has
/// no room for them now; its model cannot see images; an image is not valid.
const ATTACHMENT_CAPACITY: &str = "attachmentCapacity";
const IMAGES_UNSUPPORTED: &str = "imagesUnsupported";
const INVALID_IMAGE: &str = "invalidImage";

/// Somebody who cannot reach the agent hears so at most once per this.
pub(super) const STRANGER_QUIET: Duration = Duration::from_secs(3_600);

impl<M: Messenger> Core<M> {
    pub(super) async fn on_messenger(&mut self, event: Event) -> Result<(), BridgeError> {
        match event {
            Event::MessageAdded(message) => self.message_came(message).await,
            Event::MessageSent(message) => {
                let outgoing = self.messenger.outgoing();
                let id = message.client_msg_id;
                outgoing.is_stored(message.conversation_id, id, message.seq);
                self.is_written(id, false);
                self.message_sent(&message);
                self.part_is_out(id, true).await;
            }
            Event::SendFailed {
                client_msg_id,
                error,
                ..
            } => self.send_failed(client_msg_id, &error).await,
            Event::ConnectionStateChanged(state) => self.connection_changed(state).await?,
            Event::SignedOut => return Err(BridgeError::SignedOut),
            Event::DeviceRemoved => return Err(BridgeError::DeviceRemoved),
            Event::OpenedElsewhere => return Err(BridgeError::OpenedElsewhere),
            Event::EventsLost => tracing::warn!(event = "messenger_events_lost"),
            Event::Call(event) => self.on_call(event).await,
            Event::ContactChanged(contact) => self.contact_changed(contact.user_id, contact.state),
            Event::OutgoingActionChanged(action) => self.outgoing_changed(action).await,
            Event::AgentSettingsChanged(settings) => self.settings_changed(settings),
            other => self.on_other(other),
        }
        Ok(())
    }

    async fn connection_changed(&mut self, state: ConnectionState) -> Result<(), BridgeError> {
        let previous = self.connection.replace(state);
        self.connection_left(previous, state);
        match state {
            ConnectionState::SignedOut => Err(BridgeError::SignedOut),
            ConnectionState::DeviceRemoved => Err(BridgeError::DeviceRemoved),
            ConnectionState::OpenedElsewhere => Err(BridgeError::OpenedElsewhere),
            ConnectionState::SessionInUse => Err(BridgeError::SessionInUse),
            ConnectionState::Connected => {
                let reconnected =
                    previous.is_some_and(|previous| previous != ConnectionState::Connected);
                if reconnected {
                    tracing::info!(event = "messenger_reconnected");
                    self.contacts.forget_connections();
                    self.write();
                    self.catch_up();
                    self.close_old_cards();
                    self.update_activity(true).await;
                    self.refresh_contact_activity(true).await;
                    self.fetch_pending().await;
                    self.reconcile_actions();
                    self.refresh_settings();
                    self.refresh_audit();
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub(super) async fn on_message(&mut self, message: Message) {
        if self.ignored(&message) {
            return;
        }
        if let Some(seq) = message.seq
            && !self.seen.first_delivery(message.conversation_id, seq)
        {
            return;
        }
        self.trail_inbound(&message);
        match message.kind {
            MessageKind::Answer => self.on_answer(&message).await,
            // Another bridge's refusal never gets one back.
            MessageKind::Text
                if message.sender_id != self.owner && message.body.as_deref() == Some(PRIVATE) =>
            {
                tracing::debug!(event = "private_notice_ignored");
            }
            MessageKind::Text
                if message.sender_id != self.owner && self.backend.accepts_contacts() =>
            {
                self.contact_message(message).await;
            }
            // Another agent's bridge that is a contact talks in cards and replies, which
            // never prompt the backend, so two agents cannot loop.
            MessageKind::Rich
                if self.backend.accepts_contacts() && self.may_be_contact(message.sender_id) =>
            {
                self.contact_card(message).await;
            }
            MessageKind::Text | MessageKind::Rich if message.sender_id != self.owner => {
                self.refuse(&message);
            }
            MessageKind::Text if message.conversation_id == self.conversation => {
                self.owner_message(message).await;
            }
            _ => tracing::debug!(event = "message_ignored"),
        }
    }

    /// The owner's text to the agent, in their chat with it.
    async fn owner_message(&mut self, message: Message) {
        // A skipped text does not wait and does not hold: the bridge decided on it.
        if self.before_start(&message) {
            return tracing::info!(event = "old_text_skipped");
        }
        self.reads.waits(&message);
        if !message.attachments.is_empty() {
            return self.owner_attachments(message).await;
        }
        let seqs = message.seq.into_iter().collect();
        if let Some(text) = message.body {
            let time = self.clock.now_ms();
            self.control.record(|ring| ring.owner_text(time, &text));
            let images = Vec::new();
            self.owner_text(Input { text, images, seqs }).await;
        }
    }

    /// A message the bridge never acts on: its own, a deleted one, or one from no member.
    /// A server sends a notice, such as the audit notice that a client without its
    /// capability gets as a text, from the nil id; it is never a prompt or a contact's text.
    fn ignored(&self, message: &Message) -> bool {
        message.sender_id == self.messenger.me() || message.deleted || message.sender_id.0.is_nil()
    }

    /// The text was stored too long before the bridge started for the backend to take it
    /// (see [`crate::backend::Backend::skip_texts_older_than`]).
    pub(super) fn before_start(&self, message: &Message) -> bool {
        matches!(
            (self.skip_before_us, message.server_ts),
            (Some(limit), Some(stored)) if stored < limit
        )
    }

    /// Refuses a stranger's message; a refused one is read.
    pub(super) fn refuse(&mut self, message: &Message) {
        if self.stranger(message.sender_id, message.conversation_id) {
            let seqs: Vec<i64> = message.seq.into_iter().collect();
            self.read(message.conversation_id, &seqs);
        } else {
            self.hold_text(message.conversation_id, message.seq);
        }
    }

    /// Anyone but the owner hears [`PRIVATE`], at most once an hour; nothing reaches the
    /// backend. Whether they heard it now.
    fn stranger(&mut self, sender: UserId, conversation: ConversationId) -> bool {
        let now = Instant::now();
        let quiet = |at: &Instant| now.saturating_duration_since(*at) < STRANGER_QUIET;
        if self.strangers.get(&sender).is_some_and(quiet) {
            return false;
        }
        self.strangers.retain(|_, at| quiet(at));
        self.strangers.insert(sender, now);
        tracing::info!(event = "stranger_refused");
        let sent = self.messenger.send_text(conversation, PRIVATE);
        if let Err(error) = &sent {
            tracing::warn!(event = "send_failed", code = error.code());
        }
        sent.is_ok()
    }

    async fn on_answer(&mut self, message: &Message) {
        match self.cards.check(message, self.clock.now_ms()) {
            CardCheck::Accepted { card, values } => {
                self.card_answered(card.client_msg_id, values).await;
                // A contact's answer is held back while approvals are off.
                if message.sender_id == self.owner || !self.approvals.may_be_off() {
                    let seqs: Vec<i64> = message.seq.into_iter().collect();
                    self.read(message.conversation_id, &seqs);
                } else {
                    self.hold_text(message.conversation_id, message.seq);
                }
            }
            CardCheck::Refused(refusal) => {
                tracing::info!(event = "answer_refused", reason = ?refusal);
            }
        }
    }

    /// An accepted answer goes to whoever asked: the owner's call, a request of the
    /// backend or a contact's question.
    async fn card_answered(&mut self, id: ClientMsgId, values: Vec<String>) {
        if self.ask_answered(id, &values) {
            return;
        }
        let Some(index) = self
            .open
            .iter()
            .position(|request| request.card == Some(id))
        else {
            self.contact_card_answered(id, &values).await;
            return;
        };
        let request = self.open.remove(index);
        let answer = cards::answer_from_values(&request.kind, &values);
        tracing::info!(event = "card_answered", values = values.len());
        let time = self.clock.now_ms();
        self.control
            .record(|ring| ring.owner_answer(time, id, &values));
        self.settle(request, answer).await;
    }

    /// A command runs; else the text answers the oldest open request; else it goes to
    /// the agent.
    pub(super) async fn owner_text(&mut self, input: Input) {
        if commands::is_old_loop_command(&input.text) {
            self.reply(commands::NO_LOOP_GUARD);
            return self.owner_read(&input.seqs);
        }
        if let Some(command) = commands::parse(&input.text) {
            tracing::info!(event = "command", name = command.name());
            return self.owner_command(command, input).await;
        }
        self.close_withdrawn_requests();
        let Some(input) = self.typed_answer(input).await else {
            return;
        };
        let input = self.with_undelivered(input);
        self.send_input(input).await;
    }

    /// The bridge answers a command, so its text is read. What it passes on to the agent
    /// is read when the agent takes it.
    async fn owner_command(&mut self, command: Command, input: Input) {
        match command {
            command if self.is_for_the_terminal(&command) => {
                self.reply("Do this in the terminal.");
                self.owner_read(&input.seqs);
            }
            Command::Passthrough(text) if self.pause.is_none() => {
                self.send_input(Input { text, ..input }).await;
            }
            command => {
                self.command(command).await;
                self.owner_read(&input.seqs);
            }
        }
    }

    /// Steers the running turn (or waits for it to end without steering); waits for a
    /// slot-holding command; else prompts. After the owner's messages whose images are
    /// still downloading.
    pub(super) async fn send_to_agent(&mut self, text: String) {
        self.send_input(text.into()).await;
    }

    /// [`Self::send_to_agent`] for the `attempt`th time (from 0). While paused, the text
    /// is held until the backend is back.
    pub(super) async fn deliver(&mut self, input: Input, attempt: u32) {
        if self.pause.is_some() {
            self.hold(input);
        } else if self.turn.is_some() {
            if self.has(Capability::Steer) {
                self.steer(input, attempt).await;
            } else {
                self.queue(input);
            }
        } else if self.slot_commands > 0 {
            self.queue(input);
        } else {
            self.prompt(input, attempt);
        }
    }

    /// `input` waits in [`Core::queued`]. At most [`MAX_QUEUED_IMAGES`] images wait: an
    /// input whose images would go beyond waits without them (with a note; not at all
    /// without a caption), and the owner hears they were dropped.
    pub(super) fn queue(&mut self, mut input: Input) {
        let count = input.images.len();
        let waiting: usize = self.queued.iter().map(|input| input.images.len()).sum();
        if count > 0 && waiting + count > MAX_QUEUED_IMAGES {
            tracing::info!(event = "queued_images_dropped", count);
            input.images = Vec::new();
            self.reply(&images::too_many_waiting(count, &self.name));
            if input.text.trim().is_empty() {
                return self.owner_read(&input.seqs);
            }
            input.text = images::with_note(&input.text, &images::dropped(count));
        }
        self.owner_waits(&input.seqs);
        self.queued.push(input);
    }

    pub(super) fn prompt(&mut self, input: Input, attempt: u32) {
        tracing::info!(event = "prompt", attempt, images = input.images.len());
        self.prompt_sent(&input);
        let backend = self.backend.clone();
        let internal = self.internal.clone();
        let mut prompting = Box::pin(async move {
            let result = if input.images.is_empty() {
                backend.prompt(&input.text).await
            } else {
                backend.prompt_with_images(&input.text, &input.images).await
            };
            let _ = internal.send(Internal::Prompted {
                input,
                attempt,
                result,
            });
        });
        // The first step hands the text over, so texts that come together stay in order.
        let mut first = Context::from_waker(Waker::noop());
        if prompting.as_mut().poll(&mut first).is_pending() {
            tokio::spawn(prompting);
        }
    }

    pub(super) async fn prompted(
        &mut self,
        input: Input,
        attempt: u32,
        result: Result<(), BackendError>,
    ) {
        let did_begin = self.prompt_answered(&input.seqs);
        match result {
            Ok(()) => {
                self.prompt_of_work_ended(&input.seqs);
                self.owner_read(&input.seqs);
            }
            Err(error) if error.kind == ErrorKind::Busy => {
                if self.has(Capability::Steer) {
                    self.steer(input, attempt).await;
                } else {
                    self.wait_or_retry(input, attempt);
                }
            }
            Err(error) if error.kind == ErrorKind::RestartPending && self.pause.is_some() => {
                self.hold(input);
            }
            Err(error) => self.owner_text_failed(&error, &input.seqs, did_begin),
        }
    }

    /// Steers; a turn that is ending (or none) gets the text as a prompt later. Images go
    /// with the next prompt instead when the backend cannot steer with them, or its
    /// steering queue has no room for them now.
    async fn steer(&mut self, input: Input, attempt: u32) {
        if !input.images.is_empty() && !self.backend.steers_images() {
            tracing::info!(event = "steer_images_deferred", images = input.images.len());
            return self.wait_or_retry(input, attempt);
        }
        tracing::info!(event = "steer", images = input.images.len());
        self.steer_sent(&input.seqs);
        let outcome = if input.images.is_empty() {
            self.backend.steer(&input.text).await
        } else {
            self.backend
                .steer_with_images(&input.text, &input.images)
                .await
        };
        match outcome {
            Ok(SteerOutcome::Accepted) => self.steered(&input),
            Ok(SteerOutcome::TurnEnding | SteerOutcome::NoActiveTurn) => {
                self.wait_or_retry(input, attempt);
            }
            Ok(SteerOutcome::Rejected(reason)) if !input.images.is_empty() => {
                match reason.as_str() {
                    ATTACHMENT_CAPACITY | STEERING_IMAGES_UNSUPPORTED => {
                        tracing::info!(
                            event = "steer_images_deferred",
                            images = input.images.len()
                        );
                        self.wait_or_retry(input, attempt);
                    }
                    IMAGES_UNSUPPORTED | INVALID_IMAGE => {
                        tracing::info!(event = "steer_images_refused", reason = reason.as_str());
                        let why = images::refusal(&reason, input.images.len());
                        self.reply(&format!("{} {why}", self.name));
                        self.owner_read(&input.seqs);
                    }
                    _ => self.steer_refused(&reason, &input.seqs),
                }
            }
            Ok(SteerOutcome::Rejected(reason)) => self.steer_refused(&reason, &input.seqs),
            Err(error) => self.owner_text_failed(&error, &input.seqs, false),
        }
    }

    fn steer_refused(&mut self, reason: &str, seqs: &[i64]) {
        self.reply(&format!("{} did not take it: {reason}", self.name));
        self.owner_read(seqs);
    }

    /// The agent is busy: the text waits for the running turn (or slot-holding command)
    /// here, which sends it when it ends. With nothing here to wait for (Coda reports a
    /// turn's end before it is free again), it is prompted again after a pause, never
    /// at once; when the pauses are spent, the owner hears it was not delivered.
    fn wait_or_retry(&mut self, input: Input, attempt: u32) {
        if self.turn.is_some() || self.slot_commands > 0 {
            self.queue(input);
            return;
        }
        let retry = attempt + 1;
        let Some(delay) = retry_delay(retry) else {
            tracing::warn!(event = "prompt_undelivered", attempts = retry);
            let shown = cap(&input.text, UNDELIVERED_SHOWN);
            let shown = match input.images.len() {
                0 => shown,
                count => crate::images::peek_text(count, &shown),
            };
            self.reply(&format!(
                "{} stayed busy; this was not delivered, send it again:\n{shown}",
                self.name,
            ));
            return self.owner_read(&input.seqs);
        };
        tracing::info!(
            event = "prompt_retry_scheduled",
            retry,
            delay_ms = delay.as_millis() as u64
        );
        self.owner_waits(&input.seqs);
        let internal = self.internal.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = internal.send(Internal::Retry {
                input,
                attempt: retry,
            });
        });
    }

    /// Replies "<method> failed (<code>): <message>".
    pub(super) fn backend_failed(&self, error: &BackendError) {
        tracing::warn!(
            event = "backend_call_failed",
            method = error.method.as_str(),
            code = error.code.as_str()
        );
        self.report_error(error);
        self.trail_backend_failed(error);
        // What the model's provider says needs no name of a call before it.
        let (text, words) = (error.to_string(), "LLM error");
        let from = text.find(words).unwrap_or(0);
        self.reply(&text[from..]);
    }

    /// The server refused a card: its request is declined.
    async fn send_failed(&mut self, id: ClientMsgId, error: &SdkError) {
        tracing::warn!(event = "send_refused", code = error.code());
        self.is_not_written(id);
        self.last_word_is_out(id);
        self.card_edit_refused(id);
        if self.send_refused(id, error) {
            return;
        }
        if self.part_is_out(id, false).await {
            return;
        }
        self.keep_early(id, Early::Failed(error.clone()));
        let Some(index) = self
            .open
            .iter()
            .position(|request| request.card == Some(id))
        else {
            self.contact_question_refused(id, error.code());
            return;
        };
        let request = self.open.remove(index);
        self.cards.close(id);
        self.peek_card(Some(id), CardState::Declined);
        self.request_closed(&request, "declined", Decision::Denied);
        if let Some(responder) = request.responder {
            responder.answer(Answer::Decline);
        }
        self.card_not_shown(error.code());
        self.update_activity(false).await;
    }
}
