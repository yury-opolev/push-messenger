//! What became of the agent's messages. A message is only queued when the core has sent it:
//! the server takes or refuses it later. A tool's answer waits for that, by the message's
//! id, for at most [`CONFIRM`]. Nothing else waits: the outcome is an event like any other.
//!
//! The client sends a message again by itself after a refusal that may pass, and says
//! nothing about it. So each refusal that comes here is final, and a message without an
//! outcome is still on its way: it is called queued, never sent and never refused.
//!
//! When nobody waits for a refusal (any more), the owner gets one note for the chat until a
//! message there goes through, and the agent one line with the next text of that chat. The
//! message is not sent again and no turn starts. All this lives in memory, as the client's
//! outbox does: a restart forgets both.
//!
//! Logs carry codes only: never a text or a handle.

use std::collections::HashMap;
use std::time::Duration;

use push_sdk::{ClientMsgId, ConversationId, SdkError, UserId};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::inbound::Early;
use super::{Core, Input, TICK};
use crate::actions::{ActionCode, ActionResult};
use crate::messenger::Messenger;
use crate::render::formatted_bodies;
use crate::state::PendingKind;
use crate::trail::ActionNote;

mod words;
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
    chats: HashMap<ConversationId, Chat>,
}

/// One message as it was queued: a long one goes in parts.
pub(super) struct Queued {
    to: SentTo,
    /// The parts without an outcome.
    ids: Vec<ClientMsgId>,
    parts: usize,
    refused_parts: usize,
    refusal: Option<Refusal>,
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

/// A chat where a message was refused.
#[derive(Default)]
struct Chat {
    /// The owner had a note since a message went through there.
    is_owner_told: bool,
    /// The reason, for the agent, and whether no later message went through.
    lost: Option<(String, bool)>,
}

impl Queued {
    fn new(to: SentTo) -> Self {
        Self {
            to,
            ids: Vec::new(),
            parts: 0,
            refused_parts: 0,
            refusal: None,
            is_file: false,
        }
    }

    fn add(&mut self, id: ClientMsgId) {
        self.parts += 1;
        self.ids.push(id);
    }

    /// The next part cannot be queued.
    fn fail(&mut self, detail: String) {
        self.parts += 1;
        self.refuse(Refusal::before_queueing(ActionResult::failed(detail)));
    }

    fn refuse(&mut self, refusal: Refusal) {
        self.refused_parts += 1;
        self.refusal.get_or_insert(refusal);
    }

    /// The refusal nobody was told yet.
    fn take_refusal(&mut self) -> Option<Refusal> {
        let refusal = self.refusal.take()?;
        let is_whole = self.refused_parts == self.parts;
        Some(if is_whole {
            refusal
        } else {
            refusal.of_one_part()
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
        if let Some(chat) = self.chats.get_mut(&conversation) {
            chat.is_owner_told = false;
            if let Some((_, is_last)) = &mut chat.lost {
                *is_last = false;
            }
        }
    }

    /// The line for the agent before the next text of `conversation`, once.
    pub(super) fn take_line(&mut self, conversation: ConversationId) -> Option<String> {
        let chat = self.chats.get_mut(&conversation)?;
        let (reason, is_last) = chat.lost.take()?;
        Some(words::line(&reason, is_last))
    }

    /// A new session: it knows of none of the messages.
    pub(super) fn forget_lines(&mut self) {
        for chat in self.chats.values_mut() {
            chat.lost = None;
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
        let mut queued = Queued::new(to);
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
        let mut queued = Queued::new(SentTo::owner(self.conversation));
        for body in bodies {
            match self.send_rich(body) {
                Some(id) => queued.add(id),
                None => {
                    queued.fail(failed.to_owned());
                    break;
                }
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
        let mut queued = Queued::new(to);
        queued.is_file = is_file;
        queued.add(id);
        self.answer_when_known(queued, ActionResult::done(done), asked);
    }

    fn answer_when_known(&mut self, queued: Queued, done: ActionResult, asked: Asked) {
        let done = queued.to.result(done);
        self.track(queued, Waiter::Tool { asked, done });
    }

    /// The backend's normal answer to `user` in their direct chat.
    pub(super) fn answer_contact(&mut self, user: UserId, chat: ConversationId, text: &str) {
        let peer = self.known_peer(user);
        let handle = peer.map(|peer| peer.handle.clone()).unwrap_or_default();
        let mut queued = Queued::new(SentTo::user(chat, handle, self.is_agent(user)));
        self.queue_text(&mut queued, text);
        self.track(queued, Waiter::Nobody(None));
    }

    /// An approved chat is open (or could not be opened): the held texts go into it, and
    /// the owner hears what became of them.
    pub(super) fn approved_send(
        &mut self,
        kind: PendingKind,
        conversation: Result<ConversationId, SdkError>,
    ) {
        let PendingKind::Send {
            handle,
            texts,
            agent,
            ..
        } = kind
        else {
            return;
        };
        let conversation = match conversation {
            Ok(conversation) => conversation,
            Err(error) => {
                let why = ActionResult::from_sdk(&error);
                log_approved(why.code);
                return self.reply(&approved_but(&handle, &why.summary()));
            }
        };
        let what = match texts.len() {
            1 => format!("message to @{handle}"),
            count => format!("{count} messages to @{handle}"),
        };
        let mut queued = Queued::new(SentTo::user(conversation, handle, agent));
        for text in &texts {
            if let Some(paused) = self.loop_refusal(conversation) {
                queued.fail(paused.detail);
            } else {
                self.queue_text(&mut queued, text);
            }
            if queued.refusal.is_some() {
                break;
            }
        }
        self.track(queued, Waiter::Owner { what });
    }

    /// Queues `text`: plain to an agent (a turn for its backend, counted by the loop
    /// guard), in rich parts to a person or a group. Stops at the first part that fails.
    fn queue_text(&mut self, queued: &mut Queued, text: &str) {
        let (conversation, is_agent) = (queued.to.conversation, queued.to.kind == Kind::Agent);
        let bodies = if is_agent {
            vec![text.to_owned()]
        } else {
            formatted_bodies(None, text, self.format)
        };
        for body in &bodies {
            let sent = if is_agent {
                self.messenger.send_text(conversation, body)
            } else {
                self.messenger.send_rich(conversation, body)
            };
            match sent {
                Ok(id) => queued.add(id),
                Err(error) => {
                    tracing::warn!(event = "send_failed", code = error.code());
                    let why = format!("the message could not be sent ({})", error.code());
                    return queued.fail(why);
                }
            }
        }
        if is_agent {
            self.agent_turn(conversation, &queued.to.handle);
        }
    }

    /// Follows `queued` until each part has its outcome. That of an image or a file may
    /// have come already.
    fn track(&mut self, queued: Queued, waiter: Waiter) {
        let ids = queued.ids.clone();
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
        let sends = &mut self.contacts.sends;
        let is_it = |open: &Open| open.queued.ids.contains(&id);
        let Some(index) = sends.open.iter().position(is_it) else {
            return false;
        };
        let queued = &mut sends.open[index].queued;
        queued.ids.retain(|part| *part != id);
        if let Some(error) = refusal {
            queued.refuse(Refusal::by_server(error, &queued.to));
        }
        if queued.ids.is_empty() {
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
        let refusal = queued.take_refusal();
        match waiter {
            Waiter::Nobody(note) => {
                if let Some(refusal) = refusal {
                    self.lost(&queued, &refusal, note);
                }
            }
            waiter => self.answer(waiter, &queued.to, refusal, Word::Taken),
        }
    }

    /// The waiter gets its answer: the refusal, or else what `word` says.
    fn answer(&mut self, waiter: Waiter, to: &SentTo, refusal: Option<Refusal>, word: Word) {
        match waiter {
            Waiter::Tool { asked, done } => {
                if let Some(limit) = refusal.as_ref().filter(|refusal| refusal.is_limit()) {
                    self.tell_owner_once(to, limit);
                }
                let otherwise = match word {
                    Word::Taken => done,
                    Word::Queued => words::queued(to),
                    Word::Unknown => words::unknown(to),
                };
                self.finish_action(asked, refusal.map_or(otherwise, |refusal| refusal.result));
            }
            Waiter::Owner { what } => self.answer_owner(&what, to, refusal, word),
            Waiter::Nobody(_) => {}
        }
    }

    /// The owner hears what became of `what`, which they approved. The agent was told that
    /// the bridge sends it, so it hears of a refusal too.
    fn answer_owner(&mut self, what: &str, to: &SentTo, refusal: Option<Refusal>, word: Word) {
        let (code, note) = match (refusal, word) {
            (Some(refusal), _) => {
                let note = approved_but(&to.handle, &refusal.reason);
                let chat = self.contacts.sends.chats.entry(to.conversation);
                let chat = chat.or_default();
                chat.is_owner_told = true;
                chat.lost = Some((refusal.reason, true));
                (refusal.result.code, note)
            }
            (None, Word::Taken) => (ActionCode::Done, format!("Owner approved: {what} sent.")),
            (None, _) => (
                ActionCode::Queued,
                format!("Owner approved: {what} queued, not confirmed yet."),
            ),
        };
        log_approved(code);
        self.reply(&note);
    }

    /// Nobody waits for the refusal of `queued`: the agent hears it with the next text of
    /// the chat, and the owner in a note. `note`: a tool's, which was told "queued".
    fn lost(&mut self, queued: &Queued, refusal: &Refusal, note: Option<ActionNote>) {
        tracing::info!(
            event = "agent_message_lost",
            code = refusal.result.code.as_str()
        );
        if let Some(note) = note {
            self.trail_action_later(note, &refusal.result);
        }
        if refusal.result.code == ActionCode::WaitingForOwner {
            return;
        }
        let chat = self.contacts.sends.chats.entry(queued.to.conversation);
        chat.or_default().lost = Some((refusal.reason.clone(), true));
        // A refused file has a note of its own.
        if !queued.is_file || refusal.is_limit() {
            self.tell_owner_once(&queued.to, refusal);
        }
    }

    /// One note for the chat until a message there goes through.
    fn tell_owner_once(&mut self, to: &SentTo, refusal: &Refusal) {
        let chat = self.contacts.sends.chats.entry(to.conversation);
        if !std::mem::replace(&mut chat.or_default().is_owner_told, true) {
            self.reply(&refusal.note(to));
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
        let mut answers = Vec::new();
        for open in &mut self.contacts.sends.open {
            if !open.is_awaited() || !is_due(open) {
                continue;
            }
            let note = match &open.waiter {
                Waiter::Tool { asked, .. } => Some(asked.0.clone()),
                _ => None,
            };
            let waiter = std::mem::replace(&mut open.waiter, Waiter::Nobody(note));
            let refusal = open.queued.take_refusal();
            answers.push((waiter, open.queued.to.clone(), refusal));
        }
        for (waiter, to, refusal) in answers {
            self.answer(waiter, &to, refusal, word);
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

fn approved_but(handle: &str, why: &str) -> String {
    format!("Owner approved the chat with @{handle}, but the message was not sent: {why}.")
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
