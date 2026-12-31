//! What the backend reports about contacts and their texts.

use crate::backend::BackendEvent;
use crate::core::Core;
use crate::messenger::Messenger;

impl<M: Messenger> Core<M> {
    /// What the backend reports about a contact.
    pub(in crate::core) async fn on_contact_event(&mut self, event: BackendEvent) {
        match event {
            BackendEvent::ContactReply { contact, text } => {
                self.contact_backend_reply(&contact, &text);
            }
            BackendEvent::ContactRequest { contact, request } => {
                self.open_contact_request(&contact, request).await;
            }
            BackendEvent::OwnAgentTurn { contact, confirm } => {
                self.check_own_agent(&contact, confirm);
            }
            BackendEvent::TextState {
                contact,
                text,
                state,
                taken,
            } => {
                let chat = self
                    .contact_of(&contact)
                    .and_then(|(_, chat)| chat.direct());
                if let Some(chat) = chat {
                    self.text_state(chat, text, state).await;
                }
                drop(taken);
            }
            _ => {}
        }
    }
}
