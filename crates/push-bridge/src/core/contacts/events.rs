//! What the backend reports about contacts and their texts.

use push_sdk::{ActivityState, ConversationId, UserId};

use super::ContactChat;
use crate::backend::{BackendError, BackendEvent};
use crate::core::Core;
use crate::core::own_agents::session_texts::Origin;
use crate::core::reading::ledger::Mark;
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
            event @ (BackendEvent::AskedBy(_)
            | BackendEvent::ResultsRead
            | BackendEvent::EngineReplaced) => self.on_window(event),
            BackendEvent::PromptBegan(text) => self.program_began(&text),
            _ => {}
        }
    }

    /// The backend is about to get a contact's text. Its place, unless it was said on a call.
    pub(super) fn note_given(
        &mut self,
        chat: &ContactChat,
        origin: Option<Origin>,
    ) -> Option<Mark> {
        let origin = origin?;
        let mark = (chat.direct()?, origin.seq?);
        self.handed_over(mark, origin);
        Some(mark)
    }

    /// The backend is done with a contact's text.
    pub(in crate::core) async fn contact_prompted(
        &mut self,
        chat: ContactChat,
        text: Option<Mark>,
        result: Result<(), BackendError>,
    ) {
        self.trail_contact_ended(&chat, result.as_ref().err());
        self.approvals.contact_prompted(self.turn.is_some());
        let is_gone = matches!(&result, Err(error) if self.is_program_gone(error));
        if let Some(mark) = text {
            self.contact_text_answered(mark, is_gone);
        }
        // A program that closed says nothing: its session gets the text again.
        if let Err(error) = result
            && !is_gone
        {
            tracing::warn!(
                event = "contact_prompt_failed",
                method = error.method.as_str(),
                code = error.code.as_str()
            );
            self.contact_post(&chat, &error.to_string());
        }
        let Some(conversation) = chat.direct() else {
            return;
        };
        if !self.contact_waiting(conversation) {
            self.contact_activity(conversation, ActivityState::Idle, None)
                .await;
        }
    }

    /// The open question to `user` that their text at `chat` and `seq` answers. One that the
    /// session missed while it was offline answers nothing.
    pub(super) fn question_answered_by(
        &self,
        user: UserId,
        (chat, seq): (ConversationId, Option<i64>),
    ) -> Option<usize> {
        let is_late = seq.is_some_and(|seq| self.reads.late().contains(&(chat, seq)));
        let mut open = self.contacts.open.iter();
        let index = open.position(|request| request.user == user);
        index.filter(|_| !is_late)
    }
}
