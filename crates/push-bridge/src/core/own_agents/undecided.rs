//! Texts of other sessions that the program has and did not decide on. Such a text is handled
//! only after a last word. If the bridge or the program ends before, the next run gives it to the
//! program again. The read position alone cannot say that: later texts may be taken meanwhile. So
//! `state.json` notes the place of each one, and never its text.

use std::collections::{BTreeMap, HashMap};

use push_sdk::{ClientMsgId, ContactState, ConversationId, Message, UserId};
use tokio::time::Instant;
use uuid::Uuid;

use super::session_texts::Origin;
use crate::backend::Delivery;
use crate::core::placing::asking::{Profile, is_away};
use crate::core::placing::{Before, ContactDone};
use crate::core::reading::ledger::Mark;
use crate::core::{Core, Internal, RETRY_LONGEST, retry_delay};
use crate::messenger::Messenger;
use crate::unhandled::Undecided;

/// How many texts of one chat, and of all of them, may wait in the program. Later ones wait here.
const IN_CHAT: usize = 20;
const IN_ALL: usize = 200;

#[derive(Default)]
struct Entry {
    noted: Undecided,
    text: Option<ClientMsgId>,
    /// Its sender wants to hear what becomes of it.
    reads_cards: bool,
    /// The program has it since this run began.
    is_given: bool,
    /// The program said that its owner has to decide.
    is_waiting: bool,
    /// The card with the last word, until the server has it.
    card: Option<ClientMsgId>,
}

#[derive(Default)]
pub(in crate::core) struct UndecidedTexts(HashMap<Mark, Entry>);

impl UndecidedTexts {
    pub(in crate::core) fn load(noted: &BTreeMap<String, BTreeMap<i64, Undecided>>) -> Self {
        let chats = noted.iter().filter_map(|(chat, texts)| {
            let chat = ConversationId(Uuid::parse_str(chat).ok()?);
            Some(texts.iter().map(move |(seq, noted)| {
                let noted = noted.clone();
                let entry = Entry {
                    noted,
                    ..Entry::default()
                };
                ((chat, *seq), entry)
            }))
        });
        Self(chats.flatten().collect())
    }

    /// The program had these when the earlier run ended, so they do not run again. A sender who
    /// waits for the end hears it.
    pub(in crate::core) fn leave_given(&mut self, was_given: impl Fn(Mark) -> bool) {
        for (mark, entry) in &mut self.0 {
            if was_given(*mark) && entry.noted.is_told {
                entry.noted.decided.get_or_insert(Delivery::Closed);
            }
        }
        let is_kept =
            |mark: &Mark, entry: &Entry| entry.noted.decided.is_some() || !was_given(*mark);
        self.0.retain(|mark, entry| is_kept(mark, entry));
    }

    /// As `state.json` notes them.
    pub(in crate::core) fn noted(&self) -> BTreeMap<String, BTreeMap<i64, Undecided>> {
        let mut noted: BTreeMap<String, BTreeMap<i64, Undecided>> = BTreeMap::new();
        for ((chat, seq), entry) in &self.0 {
            let texts = noted.entry(chat.to_string()).or_default();
            texts.insert(*seq, entry.noted.clone());
        }
        noted
    }

    pub(in crate::core) fn marks(&self) -> Vec<Mark> {
        self.0.keys().copied().collect()
    }

    pub(in crate::core) fn has(&self, chat: ConversationId, seq: Option<i64>) -> bool {
        seq.is_some_and(|seq| self.0.contains_key(&(chat, seq)))
    }

    /// The last word on a text, which its sender may not have yet.
    pub(in crate::core) fn last_word(&self, mark: Mark) -> Option<Delivery> {
        self.0.get(&mark)?.noted.decided
    }

    pub(in crate::core) fn forget(&mut self, chat: ConversationId, seq: i64) {
        self.0.remove(&(chat, seq));
    }

    /// The program has enough texts of `chat`, or of all chats, to decide on.
    pub(in crate::core) fn is_full(&self, chat: ConversationId) -> bool {
        let waits = |entry: &Entry| entry.is_waiting && entry.noted.decided.is_none();
        let waiting = self.0.iter().filter(|(_, entry)| waits(entry));
        let (mut here, mut all) = (0, 0);
        for ((at, _), _) in waiting {
            all += 1;
            here += usize::from(*at == chat);
        }
        here >= IN_CHAT || all >= IN_ALL
    }

    fn find(&self, chat: ConversationId, text: ClientMsgId) -> Option<Mark> {
        let is_it = |mark: &Mark, entry: &Entry| mark.0 == chat && entry.text == Some(text);
        let found = self.0.iter().find(|(mark, entry)| is_it(mark, entry));
        found.map(|(mark, _)| *mark)
    }

    /// What `origin` says about a text that is known here.
    pub(in crate::core) fn learn(&mut self, chat: ConversationId, origin: Origin) {
        let mark = origin.seq.map(|seq| (chat, seq));
        if let Some(entry) = mark.and_then(|mark| self.0.get_mut(&mark)) {
            entry.text = Some(origin.text);
            entry.reads_cards = origin.approvals_off.is_some();
        }
    }
}

impl<M: Messenger> Core<M> {
    fn undecided(&mut self) -> &mut UndecidedTexts {
        &mut self.contacts.waiting.undecided
    }

    /// The program gets the text at `mark`. One of another session is noted until it is decided.
    pub(in crate::core) fn handed_over(&mut self, mark: Mark, origin: Origin) {
        self.contact_text_sent(mark, self.leaves_it_to_the_program(Some(origin)));
        let texts = self.undecided();
        if origin.is_session {
            texts.0.entry(mark).or_default();
        }
        texts.learn(mark.0, origin);
        if let Some(entry) = texts.0.get_mut(&mark) {
            entry.is_given = true;
            self.note_unhandled();
        }
    }

    /// The program says what becomes of `text`; the last word on it lets later ones go on.
    pub(in crate::core) async fn text_state(
        &mut self,
        chat: ConversationId,
        text: ClientMsgId,
        state: Delivery,
    ) {
        let Some(mark) = self.undecided().find(chat, text) else {
            return;
        };
        if state == Delivery::Waiting {
            return self.text_waits(mark, text);
        }
        self.settle_text(mark, state);
        self.go_on(|_| true).await;
    }

    fn text_waits(&mut self, mark: Mark, text: ClientMsgId) {
        let Some(entry) = self.undecided().0.get_mut(&mark) else {
            return;
        };
        entry.is_waiting = true;
        let is_told = std::mem::replace(&mut entry.noted.is_told, entry.reads_cards);
        if entry.reads_cards && !is_told {
            self.note_unhandled();
            self.send_state(mark.0, text, Delivery::Waiting);
        }
    }

    /// The program is done with a contact's text, or its turn began. While the owner has to
    /// decide on it, that is no last word.
    pub(in crate::core) fn text_taken(&mut self, mark: Mark) {
        let entry = self.undecided().0.get(&mark);
        if entry.is_some_and(|entry| entry.is_waiting) {
            return;
        }
        if !self.settle_text(mark, Delivery::Taken) {
            self.contact_text_taken(mark);
        }
    }

    /// `state` is the last word on the text at `mark`. `false`: nothing is noted about it.
    pub(in crate::core) fn settle_text(&mut self, mark: Mark, state: Delivery) -> bool {
        let Some(entry) = self.undecided().0.get_mut(&mark) else {
            return false;
        };
        if entry.noted.decided.is_some() {
            return true;
        }
        entry.is_waiting = false;
        // Each card counts for the server's limit between agents. A text that the session takes at
        // once is the usual case, and its sender expects nothing else.
        let is_news = state != Delivery::Taken || entry.noted.is_told;
        entry.noted.decided = (is_news && entry.reads_cards).then_some(state);
        let text = entry.text.filter(|_| entry.noted.decided.is_some());
        if state == Delivery::Taken {
            self.contact_text_taken(mark);
        } else {
            self.contact_text_over(mark);
        }
        self.send_last_word(mark, text, state);
        true
    }

    /// It is noted before it is sent, and until the server has it or refuses it. One that cannot
    /// be sent now goes out at the next start.
    fn send_last_word(&mut self, mark: Mark, text: Option<ClientMsgId>, state: Delivery) {
        self.note_unhandled();
        let Some(text) = text else {
            return self.drop_noted(mark);
        };
        let card = self.send_state(mark.0, text, state);
        if let Some(entry) = self.undecided().0.get_mut(&mark) {
            entry.card = card;
        }
    }

    fn drop_noted(&mut self, mark: Mark) {
        self.undecided().0.remove(&mark);
        self.note_unhandled();
    }

    /// The server has the card `id`, or refused it. It is not sent again.
    pub(in crate::core) fn last_word_is_out(&mut self, id: ClientMsgId) {
        let texts = &mut self.undecided().0;
        let before = texts.len();
        texts.retain(|_, entry| entry.card != Some(id));
        if texts.len() != before {
            self.note_unhandled();
        }
    }

    /// The text at `mark` is not delivered because approvals are off. `false`: its sender does not
    /// know yet that there was a question.
    pub(in crate::core) fn waiting_text_held_back(&mut self, mark: Mark) -> bool {
        self.settle_text(mark, Delivery::ApprovalsOff)
    }

    /// A text of an earlier run was decided on, and the program does not have it. When its sender
    /// heard that it waits, the sender hears too that this is over.
    pub(in crate::core) fn settle_unless_given(
        &mut self,
        (user, chat): (UserId, ConversationId),
        seq: Option<i64>,
    ) {
        let Some(mark) = seq.map(|seq| (chat, seq)) else {
            return;
        };
        let entry = self.undecided().0.get(&mark);
        let Some(entry) = entry.filter(|entry| !entry.is_given && entry.noted.decided.is_none())
        else {
            return;
        };
        let is_told = entry.noted.is_told;
        let state = self.contacts.states.get(&user).map(|(state, _)| *state);
        if !is_told || state != Some(ContactState::Accepted) || self.session_peer(user).is_none() {
            return self.drop_noted(mark);
        }
        let state = if self.approvals.may_be_off() {
            Delivery::ApprovalsOff
        } else {
            Delivery::Closed
        };
        self.settle_text(mark, state);
    }

    /// An earlier run had the last word on `message`, but maybe not the server. Who wrote it is
    /// asked in the background.
    pub(in crate::core) fn repeat_last_word(&mut self, mark: Mark, message: &Message) {
        self.reads.take_again(mark);
        let (sender, text) = (message.sender_id, message.client_msg_id);
        let (messenger, internal) = (self.messenger.clone(), self.internal.clone());
        tokio::spawn(async move {
            let asked = tokio::select! {
                () = internal.closed() => return,
                asked = ask(messenger.as_ref(), sender) => asked,
            };
            // Without an answer it stays noted for the next start.
            if let Some((profile, direct)) = asked {
                let asked = Asked {
                    mark,
                    sender,
                    text,
                    profile,
                    direct,
                };
                let _ = internal.send(Internal::Contact(ContactDone::Before(Before::LastWord(
                    asked,
                ))));
            }
        });
    }

    /// The server said who wrote the text. Only another session waits for the word on it.
    pub(in crate::core) fn last_word_asked(&mut self, asked: Asked) {
        let (mark, sender) = (asked.mark, asked.sender);
        let Some(state) = self.undecided().last_word(mark) else {
            return;
        };
        self.contacts.learn_answer(sender, asked.profile);
        let is_here = asked.direct == Some(mark.0);
        if is_here {
            self.contacts.conversations.insert(sender, mark.0);
        }
        let is_session = is_here && self.session_peer(sender).is_some();
        self.send_last_word(mark, is_session.then_some(asked.text), state);
    }
}

/// What the server said about the sender of a text.
pub(in crate::core) struct Asked {
    mark: Mark,
    sender: UserId,
    text: ClientMsgId,
    profile: Profile,
    direct: Option<ConversationId>,
}

/// Asks until the server answers; `None` when it refuses.
async fn ask<M: Messenger>(
    messenger: &M,
    sender: UserId,
) -> Option<(Profile, Option<ConversationId>)> {
    let mut missed = 0;
    loop {
        let asked_at = Instant::now();
        let answer = async {
            let peers = messenger.peers(vec![sender]).await?;
            let peer = peers.into_iter().find(|peer| peer.user_id == sender);
            Ok(((peer, asked_at), messenger.existing_direct(sender).await?))
        };
        match answer.await {
            Ok(answer) => return Some(answer),
            Err(error) if is_away(&error) => missed += 1,
            Err(error) => {
                tracing::warn!(event = "last_word_waits", code = error.code());
                return None;
            }
        }
        tokio::time::sleep(retry_delay(missed).unwrap_or(RETRY_LONGEST)).await;
    }
}
