//! Which chat a contact's text is in. Only a text in the contact's direct chat may reach
//! the backend, never one in a group. The kind of a new chat comes after its first text,
//! so a text waits here, with those after it, until the server has said the kind. While
//! the server is away the texts wait on. When it answers and still does not say the kind,
//! they are given up after a while and the owner is told: the chat may be a group, so
//! nothing is said there.

use std::collections::HashMap;
use std::sync::Arc;

use push_sdk::{ConversationId, Message, SdkError, UserId};
use tokio::sync::mpsc;

use super::contacts::ContactChat;
use super::{Core, Internal, RETRY_LONGEST, retry_delay};
use crate::backend::BackendError;
use crate::messenger::Messenger;

/// The texts waiting for the kind of their chat, by sender and chat, in order.
#[derive(Default)]
pub(super) struct Unplaced(HashMap<(UserId, ConversationId), Vec<Message>>);

/// What was done for a contact in the background.
pub(super) enum ContactDone {
    /// The backend is done with a contact's text.
    Prompted {
        chat: ContactChat,
        result: Result<(), BackendError>,
    },
    /// Whether `conversation` is the direct chat with `user`; `None`: nobody says.
    Placed {
        user: UserId,
        conversation: ConversationId,
        direct: Option<bool>,
    },
}

impl<M: Messenger> Core<M> {
    pub(super) async fn contact_done(&mut self, done: ContactDone) {
        match done {
            ContactDone::Prompted { chat, result } => self.contact_prompted(chat, result).await,
            ContactDone::Placed {
                user,
                conversation,
                direct,
            } => self.placed(user, conversation, direct).await,
        }
    }

    /// Whether `message` is in its sender's direct chat, as far as is known. While it is
    /// not, the message is kept and comes back to [`Core::contact_message`].
    pub(super) fn in_direct_chat(&mut self, message: &Message) -> bool {
        let (user, conversation) = (message.sender_id, message.conversation_id);
        if let Some(known) = self.contacts.conversations.get(&user) {
            if *known != conversation {
                tracing::debug!(event = "contact_text_elsewhere");
            }
            return *known == conversation;
        }
        let waiting = self
            .contacts
            .unplaced
            .0
            .entry((user, conversation))
            .or_default();
        waiting.push(message.clone());
        if waiting.len() == 1 {
            self.ask_kind(user, conversation);
        }
        false
    }

    /// Asks in the background: the server may be away for long.
    fn ask_kind(&self, user: UserId, conversation: ConversationId) {
        let messenger = self.messenger.clone();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let direct = kind_said(messenger, &internal, user, conversation).await;
            let _ = internal.send(Internal::Contact(ContactDone::Placed {
                user,
                conversation,
                direct,
            }));
        });
    }

    async fn placed(&mut self, user: UserId, conversation: ConversationId, direct: Option<bool>) {
        let waiting = self.contacts.unplaced.0.remove(&(user, conversation));
        let messages = waiting.unwrap_or_default();
        match direct {
            Some(true) => {
                self.contacts.conversations.insert(user, conversation);
                for message in messages {
                    self.contact_message(message).await;
                }
            }
            Some(false) => {
                tracing::debug!(event = "contact_text_elsewhere", count = messages.len());
            }
            None => self.give_up(user, messages.len()).await,
        }
    }

    /// Says to the owner alone that `count` texts of `user` were not handled.
    async fn give_up(&mut self, user: UserId, count: usize) {
        tracing::warn!(event = "contact_text_unplaced", count);
        let peer = self.peer(user).await;
        let sender = peer.filter(|peer| !peer.handle.is_empty()).map_or_else(
            || "a contact".to_owned(),
            |peer| format!("@{}", peer.handle),
        );
        self.reply(&format!(
            "Texts from {sender} that did not reach {}: {count}. The server did not say what \
             kind of chat they are in. Ask them to write again.",
            self.name
        ));
    }
}

/// Asks until the kind is said. `None` once the server has answered without it for as long
/// as a busy backend is retried, or the bridge has ended.
async fn kind_said<M: Messenger>(
    messenger: Arc<M>,
    bridge: &mpsc::UnboundedSender<Internal>,
    user: UserId,
    conversation: ConversationId,
) -> Option<bool> {
    let (mut unsaid, mut missed) = (0, 0);
    while !bridge.is_closed() {
        let pause = match messenger.is_direct(conversation, user).await {
            Ok(Some(direct)) => return Some(direct),
            Err(error) if is_away(&error) => {
                missed += 1;
                tracing::info!(event = "contact_text_waits", code = error.code(), missed);
                retry_delay(missed).unwrap_or(RETRY_LONGEST)
            }
            unknown => {
                unsaid += 1;
                let code = unknown.as_ref().map_or_else(SdkError::code, |_| "unknown");
                tracing::warn!(event = "contact_conversation_failed", code, unsaid);
                retry_delay(unsaid)?
            }
        };
        tokio::time::sleep(pause).await;
    }
    None
}

/// The server gave no answer, and may give one later. A question changes nothing there,
/// so one without an answer in time is asked again too.
fn is_away(error: &SdkError) -> bool {
    error.is_retryable() || *error == SdkError::Timeout
}

#[cfg(test)]
mod tests;
