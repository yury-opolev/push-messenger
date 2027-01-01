//! Cards that end: on the server too, so that nobody presses a button that nothing listens to. The
//! outbox is in memory. So `state.json` has such a card until the server has its end, or refuses
//! it for good.

use push_bridge_control::CardState;
use push_sdk::{ClientMsgId, Message, SdkError};

use super::OpenRequest;
use crate::core::placing::{Before, ContactDone, left::read};
use crate::core::reading::ServerCard;
use crate::core::{Core, Internal};
use crate::messenger::Messenger;
use crate::render::reply_body;
use crate::unhandled::NotedCard;

/// For a card of an earlier run that ended without closing it.
const OLD_CARD: &str = "Not answered here: the connection to the session ended.";

impl<M: Messenger> Core<M> {
    /// The card of `request` is no longer open here. With `said`, it becomes a closed reply on the
    /// server too, which nobody can answer. The server closes a card that was answered by itself.
    pub(super) fn close_card(
        &mut self,
        request: &OpenRequest,
        state: CardState,
        said: Option<&str>,
    ) {
        let Some(card) = request.card else {
            return;
        };
        self.cards.close(card);
        let open = self.reads.cards.get(&card);
        if let Some(said) = said {
            self.say_on_card(card, Some(&request.title), (said, said));
        } else if open.is_some_and(|open| open.noted.said.is_none()) {
            self.forget_card(card);
        }
        self.peek_card(Some(card), state);
    }

    /// The card becomes a closed reply with the words `said`. `noted` is what `state.json` has of
    /// them: never a text of the owner.
    pub(in crate::core) fn say_on_card(
        &mut self,
        card: ClientMsgId,
        title: Option<&str>,
        (said, noted): (&str, &str),
    ) {
        let body = reply_body(title, said, None, &[]);
        let edit = self.messenger.edit_rich(self.conversation, card, &body);
        if let Err(error) = &edit {
            tracing::warn!(event = "edit_failed", code = error.code());
        }
        if matches!(edit, Err(SdkError::Invalid(_))) {
            return self.forget_card(card);
        }
        self.reads.is_changed = true;
        if let Some(open) = self.reads.cards.get_mut(&card) {
            open.noted.said = Some(noted.to_owned());
            open.edit = edit.ok();
        }
    }

    fn forget_card(&mut self, card: ClientMsgId) {
        self.reads.is_changed |= self.reads.cards.remove(&card).is_some();
    }

    /// The server has `message`. When it asks the owner something, a later text can answer it. A
    /// card among them is closed by the next run when this one cannot.
    pub(in crate::core) fn note_card(&mut self, message: &Message) {
        let id = message.client_msg_id;
        let mut open = self.open.iter_mut();
        let Some(request) = open.find(|request| request.asks == Some(id)) else {
            return;
        };
        request.seq = message.seq;
        if let (Some(seq), Some(card)) = (message.seq, request.card) {
            let noted = NotedCard { seq, said: None };
            let open = ServerCard { noted, edit: None };
            self.reads.cards.insert(card, open);
            self.reads.is_changed = true;
        }
    }

    /// The server has the end of a card.
    pub(in crate::core) fn card_changed(&mut self, message: &Message) {
        let id = message.client_msg_id;
        let open = self.reads.cards.get(&id);
        if open.is_some_and(|open| open.noted.said.is_some()) {
            self.forget_card(id);
        }
    }

    /// The server refused the edit `id` for good: the card stays as it is.
    pub(in crate::core) fn card_edit_refused(&mut self, id: ClientMsgId) {
        let mut cards = self.reads.cards.iter();
        let card = cards.find(|(_, open)| open.edit == Some(id));
        if let Some((&card, _)) = card {
            self.forget_card(card);
        }
    }

    /// Reads the cards that nobody listens to, in the background: this device can change only a
    /// message that it knows. After a new sign-in nothing is on its way any more.
    pub(in crate::core) fn close_old_cards(&mut self) {
        let device = self.messenger.device();
        if std::mem::replace(&mut self.reads.device, device) != device {
            for open in self.reads.cards.values_mut() {
                open.edit = None;
            }
        }
        let is_open = |card: ClientMsgId| self.open.iter().any(|open| open.card == Some(card));
        for (&card, old) in &self.reads.cards {
            if old.edit.is_some() || is_open(card) {
                continue;
            }
            let seq = old.noted.seq;
            let (messenger, internal) = (self.messenger.clone(), self.internal.clone());
            let conversation = self.conversation;
            tokio::spawn(async move {
                let found = tokio::select! {
                    () = internal.closed() => return,
                    found = read(messenger.as_ref(), conversation, (seq, seq)) => found,
                };
                let read = Before::OldCard(card, found.is_some());
                let _ = internal.send(Internal::Contact(ContactDone::Before(read)));
            });
        }
    }

    /// Nobody listens to this card any more. Without an answer of the server the next connection
    /// tries again.
    pub(in crate::core) fn old_card_read(&mut self, card: ClientMsgId, is_read: bool) {
        let old = self.reads.cards.get(&card);
        let Some(old) = old.filter(|old| is_read && old.edit.is_none()) else {
            return;
        };
        let said = old.noted.said.clone();
        let said = said.unwrap_or_else(|| OLD_CARD.to_owned());
        self.say_on_card(card, None, (&said, &said));
    }
}
