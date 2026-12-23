//! What became of the agent's messages. A message is only queued when the core has sent it:
//! the server takes or refuses it later. A tool's answer waits for that, by the message's
//! id, for at most [`CONFIRM`]. Nothing else waits: the outcome is an event like any other.
//!
//! The client sends a message again by itself after a refusal that may pass, and says
//! nothing about it. So each refusal that comes here is final, and a message without an
//! outcome is still on its way: it is called queued, never sent and never refused.
//!
//! A long text goes in parts, each with its own outcome ([`parts`]): when only some are
//! refused, the agent and the owner hear which.
//!
//! When nobody waits for a refusal (any more), the owner gets a note for the chat, and the
//! agent one line with the next text of that chat ([`chats`]); a session hears of its own
//! messages only. The message is not sent again and no turn starts. All this lives in memory, as the client's
//! outbox does: a restart forgets both.
//!
//! Logs carry codes only: never a text or a handle.

use std::time::Duration;

use push_sdk::{ClientMsgId, ConversationId, SdkError, UserId};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::inbound::Early;
use super::{Core, Input, TICK};
use crate::actions::{ActionCode, ActionResult};
use crate::messenger::Messenger;
use crate::render::formatted_bodies;
use crate::state::{PendingAction, PendingKind};
use crate::trail::ActionNote;

mod chats;
mod parts;
mod words;
use chats::Chats;
use parts::{Fate, OpenParts, Parts};
use words::Refusal;
pub(super) use words::{Kind, SentTo};

/// The longest a tool's answer waits for the server's word.
const CONFIRM: Duration = Duration::from_secs(10);
/// How many messages without an outcome are remembered when nobody waits for them.
const KEPT: usize = 500;

/// A backend's action and the way its result goes back.
pub(super) type Asked = (ActionNote, oneshot::Sender<ActionResult>);

/// The agent's messages without an outcome, and the chats where one was refused.
#[derive(Default)]
pub(super) struct AgentSends {
    /// Oldest first.
    open: Vec<Open>,
    chats: Chats,
}

/// One message as it was queued.
pub(super) struct Queued {
    about: About,
    parts: Parts,
    /// The refusal nobody was told yet.
    refusal: Option<Refusal>,
}

/// Whose message it is.
#[derive(Clone)]
struct About {
    to: SentTo,
    /// When the backend asked for it (Unix ms).
    asked_ms: i64,
    is_file: bool,
}

/// Who wants to know what became of a message.
enum Waiter {
    /// A tool: `done` is its answer when the server took all of it.
    Tool { asked: Asked, done: ActionResult },
    /// The owner, who approved `what`.
    Owner { what: String },
    /// A turn's normal answer, or a tool that was told "queued": then its note.
    Nobody(Option<ActionNote>),
}

struct Open {
    queued: Queued,
    waiter: Waiter,
    deadline: Instant,
}

/// What is known when a waiter gets its answer and nothing was refused.
#[derive(Clone, Copy)]
enum Word {
    Taken,
    Queued,
    Unknown,
}

impl Queued {
    fn new(to: SentTo, asked_ms: i64) -> Self {
        Self {
            about: About {
                to,
                asked_ms,
                is_file: false,
            },
            parts: Parts::default(),
            refusal: None,
        }
    }

    /// The part `text` was queued, or it cannot be for the reason given.
    fn add(&mut self, text: &str, queued: Result<ClientMsgId, String>) {
        let fate = match queued {
            Ok(id) => Fate::Open(id),
            Err(detail) => {
                self.refuse(Refusal::before_queueing(ActionResult::failed(detail)));
                Fate::Refused
            }
        };
        self.parts.add(text, fate);
    }

    /// Of several refusals the first counts, but a limit wins: its wait holds for all that
    /// is sent again. Another reason is named beside it.
    fn refuse(&mut self, refusal: Refusal) {
        self.refusal = Some(match self.refusal.take() {
            None => refusal,
            Some(first) if refusal.is_stricter_than(&first) => refusal.beside(&first),
            Some(first) => first.beside(&refusal),
        });
    }

    /// The refusal nobody was told yet, with the parts it is about.
    fn take_refusal(&mut self, open: OpenParts) -> Option<Refusal> {
        let refusal = self.refusal.take()?.with_other_reason();
        Some(match self.parts.report(open) {
            Some(tally) => refusal.of_parts(tally),
            None => refusal,
        })
    }
}

impl Open {
    fn is_awaited(&self) -> bool {
        !matches!(self.waiter, Waiter::Nobody(_))
    }
}

impl AgentSends {
    fn add(&mut self, open: Open) {
        if self.open.len() >= KEPT
            && let Some(oldest) = self.open.iter().position(|open| !open.is_awaited())
        {
            self.open.remove(oldest);
        }
        self.open.push(open);
    }

    /// A message in `conversation` went through.
    pub(super) fn went_through(&mut self, conversation: ConversationId) {
        self.chats.went_through(conversation);
    }

    /// The line for the agent before the next text of `conversation`, once.
    pub(super) fn take_line(&mut self, conversation: ConversationId) -> Option<String> {
        self.chats.take_line(conversation)
    }

    /// The owner stopped the agent: it has given up its running tool calls.
    pub(super) fn stopped(&mut self, now_ms: i64) {
        self.chats.stopped(now_ms);
    }

    /// The backend started, with a new session or the one it had.
    pub(super) fn session_started(&mut self, is_new: bool, now_ms: i64) {
        self.chats.stopped(now_ms);
        if is_new {
            self.chats.new_session(now_ms);
        }
    }
}

impl<M: Messenger> Core<M> {
    /// Sends the backend's `text` to `to`, unless the loop guard paused the chat; the tool
    /// is answered once the server took or refused it.
    pub(super) fn deliver_text(&mut self, to: SentTo, text: &str, asked: Asked) {
        if let Some(refused) = self.loop_refusal(to.conversation) {
            return self.finish_action(asked, refused);
        }
        let done = ActionResult::done(format!("sent to {}", to.name()));
        let mut queued = Queued::new(to, self.asked_ms(&asked));
        self.queue_text(&mut queued, text);
        self.answer_when_known(queued, done, asked);
    }

    /// `send_message` or `notify_owner`: `bodies` go into the owner's chat.
    pub(super) fn deliver_to_owner(
        &mut self,
        bodies: &[String],
        done: ActionResult,
        failed: &str,
        asked: Asked,
    ) {
        let to = SentTo::owner(self.conversation);
        let mut queued = Queued::new(to, self.asked_ms(&asked));
        for body in bodies {
            if queued.refusal.is_some() {
                queued.parts.add(&text_of(body), Fate::Untried);
            } else {
                let id = self.send_rich(body).ok_or_else(|| failed.to_owned());
                queued.add(&text_of(body), id);
            }
        }
        self.answer_when_known(queued, done, asked);
    }

    /// An image or a file was queued as message `id`: the tool is answered with `done` once
    /// the server took it.
    pub(super) fn attachment_queued(
        &mut self,
        (to, id): (SentTo, ClientMsgId),
        is_file: bool,
        done: &str,
        asked: Asked,
    ) {
        let mut queued = Queued::new(to, self.asked_ms(&asked));
        queued.about.is_file = is_file;
        queued.add("", Ok(id));
        self.answer_when_known(queued, ActionResult::done(done), asked);
    }

    fn answer_when_known(&mut self, queued: Queued, done: ActionResult, asked: Asked) {
        let done = queued.about.to.result(done);
        self.track(queued, Waiter::Tool { asked, done });
    }

    fn asked_ms(&self, (note, _): &Asked) -> i64 {
        let ago = i64::try_from(note.started.elapsed().as_millis()).unwrap_or(i64::MAX);
        self.clock.now_ms().saturating_sub(ago)
    }

    /// The backend's normal answer to `user` in their direct chat.
    pub(super) fn answer_contact(&mut self, user: UserId, chat: ConversationId, text: &str) {
        let peer = self.known_peer(user);
        let handle = peer.map(|peer| peer.handle.clone()).unwrap_or_default();
        let to = SentTo::user(chat, handle, self.is_agent(user));
        let mut queued = Queued::new(to, self.clock.now_ms());
        self.queue_text(&mut queued, text);
        self.track(queued, Waiter::Nobody(None));
    }

    /// An approved chat is open (or could not be opened): the held texts go into it, and
    /// the owner hears what became of them.
    pub(super) fn approved_send(
        &mut self,
        pending: PendingAction,
        conversation: Result<ConversationId, SdkError>,
    ) {
        let PendingKind::Send {
            handle,
            texts,
            agent,
            ..
        } = pending.kind
        else {
            return;
        };
        let conversation = match conversation {
            Ok(conversation) => conversation,
            Err(error) => {
                let why = ActionResult::from_sdk(&error);
                log_approved(why.code);
                return self.reply(&approved_but(&handle, &why.summary(), None));
            }
        };
        let what = match texts.len() {
            1 => format!("message to @{handle}"),
            count => format!("{count} messages to @{handle}"),
        };
        let to = SentTo::user(conversation, handle, agent);
        let mut queued = Queued::new(to, pending.created_at_ms);
        for text in &texts {
            self.queue_text(&mut queued, text);
        }
        self.track(queued, Waiter::Owner { what });
    }

    /// Queues `text`: plain to an agent (a turn for its backend, counted by the loop
    /// guard), in rich parts to a person or a group. After a part that fails, no other is
    /// tried.
    fn queue_text(&mut self, queued: &mut Queued, text: &str) {
        if queued.about.to.kind != Kind::Agent {
            for body in formatted_bodies(None, text, self.format) {
                self.queue_part(queued, &text_of(&body), &body);
            }
            return;
        }
        self.queue_part(queued, text, text);
        if queued.refusal.is_none() {
            let to = &queued.about.to;
            self.agent_turn(to.conversation, &to.handle);
        }
    }

    /// Queues `body`, which reads `text`.
    fn queue_part(&self, queued: &mut Queued, text: &str, body: &str) {
        if queued.refusal.is_some() {
            return queued.parts.add(text, Fate::Untried);
        }
        let conversation = queued.about.to.conversation;
        if let Some(paused) = self.loop_refusal(conversation) {
            return queued.add(text, Err(paused.detail));
        }
        let sent = match queued.about.to.kind {
            Kind::Agent => self.messenger.send_text(conversation, body),
            _ => self.messenger.send_rich(conversation, body),
        };
        let id = sent.map_err(|error| {
            tracing::warn!(event = "send_failed", code = error.code());
            format!("the message could not be sent ({})", error.code())
        });
        queued.add(text, id);
    }

    /// Follows `queued` until each part has its outcome. That of an image or a file may
    /// have come already.
    fn track(&mut self, queued: Queued, waiter: Waiter) {
        let ids = queued.parts.open();
        let open = Open {
            queued,
            waiter,
            deadline: Instant::now() + CONFIRM,
        };
        if ids.is_empty() {
            return self.all_decided(open);
        }
        self.contacts.sends.add(open);
        for id in ids {
            match self.intake.take_early(id) {
                Some(Early::Stored) => self.send_taken(id),
                Some(Early::Failed(error)) => self.send_refused(id, &error),
                None => false,
            };
        }
    }

    /// Part `id` of a message was taken, or refused with `refusal`. Whether it is followed.
    pub(super) fn send_decided(&mut self, id: ClientMsgId, refusal: Option<&SdkError>) -> bool {
        let fate = match refusal {
            Some(_) => Fate::Refused,
            None => Fate::Taken,
        };
        let sends = &mut self.contacts.sends;
        let decide = |open: &mut Open| open.queued.parts.decide(id, fate);
        let Some(index) = sends.open.iter_mut().position(decide) else {
            return false;
        };
        let queued = &mut sends.open[index].queued;
        if let Some(error) = refusal {
            queued.refuse(Refusal::by_server(error, &queued.about.to));
        }
        if queued.parts.open().is_empty() {
            let open = sends.open.remove(index);
            self.all_decided(open);
        }
        true
    }

    /// Each part has its outcome.
    fn all_decided(&mut self, open: Open) {
        let Open {
            mut queued, waiter, ..
        } = open;
        let refusal = queued.take_refusal(OpenParts::MayStillGo);
        match (waiter, refusal) {
            (Waiter::Nobody(note), Some(refusal)) => self.lost(&queued.about, refusal, note),
            (Waiter::Nobody(_), None) => {}
            (waiter, Some(refusal)) => self.answer_refused(waiter, &queued.about, refusal),
            (waiter, None) => self.answer(waiter, Word::Taken, &queued),
        }
    }

    /// The waiter hears that nothing was refused so far, and what `word` says.
    fn answer(&mut self, waiter: Waiter, word: Word, queued: &Queued) {
        let (to, progress) = (&queued.about.to, queued.parts.progress());
        match waiter {
            Waiter::Tool { asked, done } => {
                let result = match word {
                    Word::Taken => done,
                    Word::Queued => words::queued(to, progress),
                    Word::Unknown => words::unknown(to, progress),
                };
                self.finish_action(asked, result);
            }
            Waiter::Owner { what } => {
                let (code, how) = match word {
                    Word::Taken => (ActionCode::Done, "sent"),
                    _ => (ActionCode::Queued, "queued, not confirmed yet"),
                };
                log_approved(code);
                self.reply(&format!("Owner approved: {what} {how}."));
            }
            Waiter::Nobody(_) => {}
        }
    }

    /// The waiter hears of the refusal.
    fn answer_refused(&mut self, waiter: Waiter, about: &About, refusal: Refusal) {
        match waiter {
            Waiter::Tool { asked, .. } => {
                let is_heard =
                    !asked.1.is_closed() && !self.contacts.sends.chats.is_given_up(about.asked_ms);
                self.finish_action(asked, refusal.result.clone());
                if !is_heard {
                    self.tell_later(about, refusal);
                } else if refusal.is_limit() {
                    self.tell_owner(about, &refusal);
                }
            }
            Waiter::Owner { .. } => self.approved_refused(about, refusal),
            Waiter::Nobody(note) => self.lost(about, refusal, note),
        }
    }

    /// What the owner approved was refused. The agent was told that the bridge sends it, so it
    /// hears of the refusal too.
    fn approved_refused(&mut self, about: &About, refusal: Refusal) {
        log_approved(refusal.result.code);
        let parts = refusal.parts.as_ref();
        let parts = parts.map(|tally| tally.in_numbers.as_str());
        self.reply(&approved_but(&about.to.handle, &refusal.reason, parts));
        let chats = &mut self.contacts.sends.chats;
        chats.told(about.to.conversation, &refusal);
        chats.keep(about.to.conversation, refusal, about.asked_ms);
    }

    /// Nobody waits for the refusal. `note`: a tool's, which was told "queued".
    fn lost(&mut self, about: &About, refusal: Refusal, note: Option<ActionNote>) {
        tracing::info!(
            event = "agent_message_lost",
            code = refusal.result.code.as_str()
        );
        if let Some(note) = note {
            self.trail_action_later(note, &refusal.result);
        }
        self.tell_later(about, refusal);
    }

    /// The agent hears of the refusal with the next text of the chat, and the owner in a
    /// note.
    fn tell_later(&mut self, about: &About, refusal: Refusal) {
        if refusal.result.code == ActionCode::WaitingForOwner {
            return;
        }
        // A refused file has a note of its own.
        if !about.is_file || refusal.is_limit() {
            self.tell_owner(about, &refusal);
        }
        let chats = &mut self.contacts.sends.chats;
        chats.keep(about.to.conversation, refusal, about.asked_ms);
    }

    fn tell_owner(&mut self, about: &About, refusal: &Refusal) {
        let chats = &mut self.contacts.sends.chats;
        if chats.note(about.to.conversation, refusal) {
            self.reply(&refusal.note(&about.to));
        }
    }

    /// Whoever waited long enough hears that the message is queued. The core looks every
    /// [`TICK`], so it looks ahead by one.
    pub(super) fn expire_sends(&mut self) {
        let soon = Instant::now() + TICK;
        self.stop_waiting(Word::Queued, |open| open.deadline <= soon);
    }

    /// The bridge stops: its messages without an outcome may be stored or lost.
    pub(super) fn close_sends(&mut self) {
        self.stop_waiting(Word::Unknown, |_| true);
    }

    fn stop_waiting(&mut self, word: Word, is_due: impl Fn(&Open) -> bool) {
        let fate = match word {
            Word::Unknown => OpenParts::NotKnown,
            _ => OpenParts::MayStillGo,
        };
        let sends = &mut self.contacts.sends.open;
        let (due, kept) = std::mem::take(sends)
            .into_iter()
            .partition::<Vec<_>, _>(|open| open.is_awaited() && is_due(open));
        *sends = kept;
        for mut open in due {
            let note = match &open.waiter {
                Waiter::Tool { asked, .. } => Some(asked.0.clone()),
                _ => None,
            };
            let waiter = std::mem::replace(&mut open.waiter, Waiter::Nobody(note));
            match open.queued.take_refusal(fate) {
                Some(refusal) => self.answer_refused(waiter, &open.queued.about, refusal),
                None => self.answer(waiter, word, &open.queued),
            }
            self.contacts.sends.add(open);
        }
    }

    /// The owner's `input`, after the line about a message to them that was refused late.
    pub(super) fn with_undelivered(&mut self, mut input: Input) -> Input {
        if let Some(line) = self.contacts.sends.take_line(self.conversation) {
            input.text = format!("{line}\n\n{}", input.text);
        }
        input
    }
}

/// `parts`: what became of them, when only some were refused.
fn approved_but(handle: &str, why: &str, parts: Option<&str>) -> String {
    let approved = format!("Owner approved the chat with @{handle}, but");
    match parts {
        Some(parts) => format!("{approved} not all of it was sent: {why}. {parts}"),
        None => format!("{approved} the message was not sent: {why}."),
    }
}

/// The text of a rich body.
fn text_of(body: &str) -> String {
    let body = serde_json::from_str::<serde_json::Value>(body).unwrap_or_default();
    let text = body["params"]["text"].as_str();
    text.unwrap_or_default().to_owned()
}

fn log_approved(code: ActionCode) {
    tracing::info!(
        event = "agent_action",
        kind = "send_message",
        code = code.as_str()
    );
}

#[cfg(test)]
mod tests;
