//! What was written to an attached session while it was offline. Each sign-in of a session is a
//! new device, and the server starts a new device at that moment. So the bridge has a record of
//! each text ([`super::ledger`]), and reads the rest from the server itself. New messages wait
//! meanwhile, so the order stays.

use std::collections::{BTreeMap, HashMap, HashSet};

use push_bridge_control::PeekKind;
use push_sdk::{ClientMsgId, ConnectionState, ConversationId, Message};
use uuid::Uuid;

use super::ReadMarks;
use super::asking::{ChatMissed, Cut, Found, Missed, Open, Question};
use super::ledger::{Ledger, Mark};
use crate::commands::{self, Command};
use crate::core::placing::{Before, ContactDone};
use crate::core::{Core, Internal};
use crate::mask::cap;
use crate::messenger::Messenger;
use crate::render::reply_bodies;
use crate::unhandled::{Stage, Unhandled};

const NOT_READ: &str = "Some texts from while this session was offline cannot be read now. \
                        The next connection tries again.";
/// Characters of a text that the owner reads again in a line about it.
const QUOTED: usize = 200;

/// How far an attached session got in its chats.
#[derive(Default)]
pub(super) struct Progress {
    pub(super) ledger: Ledger,
    /// What an earlier run had and did not finish, until it is read again.
    open: Open,
    /// The messages that wait while the chats are read; `None`: nothing is read.
    behind: Option<Vec<Message>>,
    /// The connection was away again meanwhile.
    is_again: bool,
    /// The owner knows that something could not be read.
    is_gap_told: bool,
    /// The work that went on when the connection went still goes on.
    is_turn_from_before: bool,
    /// The missed texts that are not done. They take no room from live ones and answer no card.
    pub(super) late: HashSet<Mark>,
    /// The lines about texts that do not run again, until the server has them.
    telling: HashMap<ClientMsgId, Mark>,
}

impl Progress {
    /// What was missed is not read yet, or could not be read.
    fn has_unread(&self) -> bool {
        self.behind.is_some() || self.is_gap_told
    }
}

impl ReadMarks {
    /// An earlier run noted how far it got. Then its open texts come again by themselves.
    pub(in crate::core) fn knows_progress(&self) -> bool {
        self.progress.ledger.is_known()
    }

    pub(super) fn load_progress(&mut self, noted: &Unhandled) {
        self.progress.ledger = Ledger::load(noted);
        for (chat, record) in noted.seen.iter().flatten() {
            let Ok(chat) = Uuid::parse_str(chat).map(ConversationId) else {
                continue;
            };
            // An undecided text has a way of its own (see `own_agents::undecided`).
            let is_open = |(seq, stage): &(i64, Stage)| match stage {
                Stage::Known => !noted.is_undecided(chat, *seq),
                Stage::Handed | Stage::Begun => true,
                Stage::Done => false,
            };
            let texts = record.texts.iter().map(|(seq, stage)| (*seq, *stage));
            let open: BTreeMap<i64, Stage> = texts.filter(is_open).collect();
            for (seq, _) in open.iter().filter(|(_, stage)| **stage != Stage::Begun) {
                self.chat(chat).waiting.insert(*seq, false);
            }
            self.progress.open.insert(chat, open);
        }
    }

    /// The program had the text at `mark`, and nobody heard an end.
    pub(in crate::core) fn was_given(&self, mark: Mark) -> bool {
        let stage = self.progress.ledger.stage(mark);
        matches!(stage, Some(Stage::Handed | Stage::Begun))
    }

    /// The missed texts that are not done.
    pub(in crate::core) fn late(&self) -> &HashSet<Mark> {
        &self.progress.late
    }

    /// Whether the text made of `seqs` can answer what the server has at `asked`. Its writer must
    /// have seen that: an old "yes" is no answer to a new question.
    pub(in crate::core) fn can_answer(
        &self,
        asked: Option<i64>,
        chat: ConversationId,
        seqs: &[i64],
    ) -> bool {
        let is_late = |seq: &i64| self.progress.late.contains(&(chat, *seq));
        let is_after = |asked: i64| seqs.iter().max().is_some_and(|seq| *seq > asked);
        !seqs.iter().any(is_late) && asked.is_some_and(is_after)
    }

    /// The turn is over, so a command from before is not for the next one.
    pub(in crate::core) fn turn_from_before_ended(&mut self) {
        self.progress.is_turn_from_before = false;
    }
}

impl<M: Messenger> Core<M> {
    /// A message from the server. It waits while older ones are read.
    pub(in crate::core) async fn message_came(&mut self, message: Message) {
        self.is_passed(&message);
        if let Some(behind) = &mut self.reads.progress.behind {
            return behind.push(message);
        }
        self.reads.is_changed = true;
        if !self.reads.progress.ledger.arrives(&message) {
            return tracing::debug!(event = "text_done_already");
        }
        self.note_progress();
        self.handle(message).await;
    }

    /// `message` stands below all that the bridge wrote: none of that changes any more.
    fn is_passed(&self, message: &Message) {
        if message.sender_id != self.messenger.me() {
            let outgoing = self.messenger.outgoing();
            outgoing.came(message.conversation_id, message.seq);
        }
    }

    /// Handles `message`. A text that nothing waits for then is done.
    pub(in crate::core) async fn handle(&mut self, message: Message) {
        let mark = message.seq.map(|seq| (message.conversation_id, seq));
        self.on_message(message).await;
        if let Some(mark) = mark.filter(|mark| self.is_forgotten(*mark)) {
            self.reads.finish(mark);
        }
    }

    fn is_forgotten(&self, (chat, seq): Mark) -> bool {
        let marks = self.reads.chats.get(&chat);
        let waits = marks.is_some_and(|marks| marks.waiting.contains_key(&seq));
        self.reads.progress.ledger.stage((chat, seq)) == Some(Stage::Known)
            && !waits
            && !self.contacts.waiting.undecided.has(chat, Some(seq))
    }

    /// `message` was edited or deleted while it waited behind older ones.
    pub(in crate::core) fn changed_behind(&mut self, message: &Message) {
        let behind = self.reads.progress.behind.iter_mut().flatten();
        for kept in behind.filter(|kept| kept.client_msg_id == message.client_msg_id) {
            kept.clone_from(message);
        }
    }

    /// Notes each change at once: a text that is handled must not come again.
    pub(in crate::core) fn note_progress(&mut self) {
        if self.reads.knows_progress() && std::mem::take(&mut self.reads.is_changed) {
            self.note_unhandled();
        }
    }

    /// The work that goes on as the connection goes is what a missed `/stop` means. One that is still
    /// unread from an earlier break means no newer work.
    pub(in crate::core) fn connection_left(
        &mut self,
        previous: Option<ConnectionState>,
        now: ConnectionState,
    ) {
        let was_here = previous.is_none_or(|previous| previous == ConnectionState::Connected);
        if was_here && now != ConnectionState::Connected && !self.reads.progress.has_unread() {
            self.reads.progress.is_turn_from_before = self.is_working();
        }
    }

    /// Reads what an attached session missed, in the background.
    pub(in crate::core) fn catch_up(&mut self) {
        if !self.backend.is_attached() {
            return;
        }
        let progress = &mut self.reads.progress;
        if progress.behind.is_some() {
            progress.is_again = true;
            return;
        }
        progress.behind = Some(Vec::new());
        let question = Question {
            me: self.messenger.me(),
            owner: self.owner,
            records: progress.ledger.chats().cloned(),
            open: std::mem::take(&mut progress.open),
        };
        let (messenger, internal) = (self.messenger.clone(), self.internal.clone());
        tokio::spawn(async move {
            let missed = tokio::select! {
                () = internal.closed() => return,
                missed = question.ask(messenger.as_ref()) => missed,
            };
            let missed = ContactDone::Before(Before::Missed(missed));
            let _ = internal.send(Internal::Contact(missed));
        });
    }

    /// The missed texts are handled like new ones, and then what came meanwhile.
    pub(in crate::core) async fn missed_read(&mut self, missed: Missed) {
        let behind = self.reads.progress.behind.take().unwrap_or_default();
        let texts = self.record_missed(missed, &behind);
        tracing::info!(event = "missed_texts_read", count = texts.len());
        // All of them before the first is handled: the bridge may end in between.
        self.note_progress();
        for text in texts {
            self.take_missed_text(text).await;
        }
        for message in behind {
            self.message_came(message).await;
        }
        if std::mem::take(&mut self.reads.progress.is_again) {
            self.catch_up();
        }
    }

    /// Takes what was read into the record. The texts to handle, oldest first.
    fn record_missed(&mut self, missed: Missed, behind: &[Message]) -> Vec<Message> {
        self.reads.is_changed = true;
        self.reads.progress.open = missed.open;
        let Some(chats) = missed.chats else {
            self.reads.progress.ledger.miss(None);
            self.tell_gap(self.reads.knows_progress());
            return Vec::new();
        };
        self.begin_record(behind);
        let unread = chats.iter().filter(|read| read.found.is_none());
        let unread: HashSet<ConversationId> = unread.map(|read| read.chat).collect();
        self.tell_gap(!unread.is_empty());
        self.reads.progress.ledger.miss(Some(unread));
        for (chat, seq) in missed.gone {
            self.forget_text(chat, Some(seq));
        }
        let mut texts = Vec::new();
        for ChatMissed { chat, last, found } in chats {
            if let Some(found) = found {
                texts.extend(self.record_chat((chat, last), found));
            }
        }
        texts.sort_by_key(|text| (text.server_ts, text.seq));
        texts
    }

    /// The first look. What an older version left, and this run took up already, is not finished.
    fn begin_record(&mut self, behind: &[Message]) {
        if self.reads.knows_progress() {
            return;
        }
        self.reads.progress.ledger.begin(behind);
        let waiting = self.reads.chats.iter().flat_map(|(chat, marks)| {
            let seqs = marks.waiting.keys();
            seqs.map(move |seq| (*chat, *seq))
        });
        let waiting: Vec<Mark> = waiting.collect();
        for mark in waiting {
            self.reads.progress.ledger.add(mark);
        }
        for (mark, stage) in self.reads.prompts.contact_stages(&self.reads.chats) {
            // Without a word of the program nobody decided on the text of a session.
            if !self.contacts.waiting.undecided.has(mark.0, Some(mark.1)) {
                self.reads.progress.ledger.add(mark);
                self.reads.progress.ledger.set(mark, stage);
            }
        }
    }

    /// The texts that an older version left in `chat` are in the record from now on, all of them
    /// before the first is handled. Without a record yet, [`Self::begin_record`] takes them.
    pub(in crate::core) fn record_left(&mut self, chat: ConversationId, texts: &[Message]) {
        if !self.reads.knows_progress() {
            return;
        }
        for text in texts.iter().filter(|text| !text.deleted) {
            if let Some(seq) = text.seq {
                self.reads.progress.ledger.add((chat, seq));
            }
        }
        self.contacts.waiting.left_is_recorded(chat);
        self.reads.is_changed = true;
        self.note_progress();
    }

    fn record_chat(&mut self, (chat, last): Mark, found: Found) -> Vec<Message> {
        self.leave_out("", found.own_left_out);
        for (writer, count) in found.others_left_out {
            match writer {
                Some(peer) if self.inbound_allows(Some(&peer)) => {
                    self.leave_out(&format!(" of @{}", peer.handle), count);
                }
                Some(_) => {}
                None => self.leave_out(" of others", count),
            }
        }
        for cut in found.cut {
            self.tell_cut(cut);
        }
        for text in &found.texts {
            self.is_passed(text);
            self.reads.waits(text);
            if let Some(seq) = text.seq {
                self.reads.progress.ledger.add((chat, seq));
                self.reads.progress.late.insert((chat, seq));
            }
        }
        self.reads.progress.ledger.is_read(chat, last);
        for seq in found.gone {
            self.forget_text(chat, Some(seq));
        }
        found.texts
    }

    /// The owner reads once that something could not be read.
    fn tell_gap(&mut self, is_gap: bool) {
        let was_told = std::mem::replace(&mut self.reads.progress.is_gap_told, is_gap);
        if is_gap && !was_told {
            self.reply(NOT_READ);
        }
    }

    /// The owner reads how many older texts do not come, and `whose`.
    fn leave_out(&mut self, whose: &str, count: usize) {
        let (texts, were) = match count {
            0 => return,
            1 => ("text", "was"),
            _ => ("texts", "were"),
        };
        self.reply(&format!(
            "{count} older {texts}{whose} from while this session was offline {were} left out."
        ));
    }

    /// The owner reads that a text does not run again. What another agent wrote is not shown.
    fn tell_cut(&mut self, cut: Cut) {
        let Some(seq) = cut.message.seq else {
            return;
        };
        let text = cut.message.body.as_deref().unwrap_or_default().trim();
        let what = match cut.writer {
            Some(writer) => format!("a text of {writer}"),
            None if text.is_empty() => "a message without a text".to_owned(),
            None => format!("\"{}\"", cap(text, QUOTED)),
        };
        let line = if !cut.has_begun {
            format!(
                "It is not clear whether the session began with {what} before the connection \
                 ended. Send it again if it is to run."
            )
        } else {
            // The pipe also ends when somebody only turns the connection off.
            format!(
                "The connection to the session ended in the turn of {what}. \
                 The work may still go on. The text does not run again by itself."
            )
        };
        let mark = (cut.message.conversation_id, seq);
        for body in reply_bodies(None, &line) {
            if let Some(id) = self.send_rich_as(&body, PeekKind::Note) {
                self.reads.progress.telling.insert(id, mark);
            }
        }
    }

    /// The server has the line `id` about a text: that is the end of the text.
    pub(super) fn cut_told(&mut self, id: ClientMsgId) {
        if let Some((chat, seq)) = self.reads.progress.telling.remove(&id) {
            self.read(chat, &[seq]);
        }
    }

    async fn take_missed_text(&mut self, text: Message) {
        let Some(word) = self.old_command(&text) else {
            return self.handle(text).await;
        };
        self.reply(&format!("{word} was not run: this session was offline."));
        let seqs: Vec<i64> = text.seq.into_iter().collect();
        self.read(text.conversation_id, &seqs);
    }

    /// The owner's command in `text` that the bridge would run. It was meant for the session as it
    /// was then. Only a `/stop` runs, while the turn from then still runs.
    fn old_command(&self, text: &Message) -> Option<String> {
        let body = text.body.as_deref();
        let body = body.filter(|_| text.sender_id == self.owner)?;
        let is_old = match commands::parse(body)? {
            Command::Passthrough(_) => false,
            Command::Stop => !self.reads.progress.is_turn_from_before,
            _ => true,
        };
        let word = body.split_whitespace().next().unwrap_or_default();
        is_old.then(|| word.to_owned())
    }
}
