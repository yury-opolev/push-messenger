//! The texts of other agents that the program has, and what it says about them.

use std::sync::{Arc, Mutex};

use push_sdk::ClientMsgId;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::super::{contact_frame, lock, text};
use super::{AttachBackend, prompt};
use crate::backend::{
    Backend, BackendError, BackendEvent, ContactId, ContactInfo, Delivery, ErrorKind, Taken,
};

/// Oldest first. The core gives only so many at a time, and each leaves with its last word.
#[derive(Default)]
pub(super) struct Texts(Mutex<Vec<Given>>);

/// One text that the program got as the prompt `prompt`.
struct Given {
    prompt: String,
    contact: ContactId,
    text: Option<ClientMsgId>,
    /// The program said that its owner has to decide.
    is_waiting: bool,
    /// The next text of the same sender waits until this is dropped.
    taken: Option<Taken>,
}

impl Texts {
    pub(super) fn given(
        &self,
        prompt: &str,
        (contact, text): (ContactId, Option<ClientMsgId>),
        taken: Taken,
    ) {
        lock(&self.0).push(Given {
            prompt: prompt.to_owned(),
            contact,
            text,
            is_waiting: false,
            taken: Some(taken),
        });
    }

    /// What a turn that starts drops: such a turn says that the program has the text `prompt`.
    pub(super) fn taken_by_turn(self: &Arc<Self>, prompt: &str) -> Taken {
        let (begun, has_begun) = oneshot::channel();
        let (texts, prompt) = (Arc::clone(self), prompt.to_owned());
        tokio::spawn(async move {
            if has_begun.await.is_err() {
                texts.done(&prompt);
            }
        });
        begun
    }

    /// The program is done with `prompt`, which is no word on a text that waits for its owner.
    pub(super) fn done(&self, prompt: &str) {
        lock(&self.0).retain(|given| given.prompt != prompt || given.is_waiting);
    }

    /// `attach/promptState`. What comes after the last word on a text is no news.
    pub(super) fn reported(&self, params: &Value) -> Option<BackendEvent> {
        let (prompt, state) = (text(params, "promptId"), text(params, "state"));
        let state = Delivery::parse(&state).filter(|state| *state != Delivery::ApprovalsOff)?;
        let mut texts = lock(&self.0);
        let index = texts.iter().position(|given| given.prompt == prompt)?;
        let given = &mut texts[index];
        let was_waiting = std::mem::replace(&mut given.is_waiting, true);
        if was_waiting && state == Delivery::Waiting {
            return None;
        }
        let (contact, id) = (given.contact.clone(), given.text);
        let taken = given.taken.take();
        if state != Delivery::Waiting {
            texts.remove(index);
        }
        Some(BackendEvent::TextState {
            contact,
            text: id?,
            state,
            taken,
        })
    }
}

impl AttachBackend {
    /// Gives the program the text of another agent, and waits for the answer.
    pub(super) async fn give_text(
        &self,
        (contact, info): (ContactId, ContactInfo),
        text: &str,
        taken: Taken,
    ) -> Result<(), BackendError> {
        let mut params = prompt(&contact_frame(&info, text), "agent");
        params["sender"] = sender(&info);
        let id = params["promptId"].as_str().unwrap_or_default().to_owned();
        self.texts.given(&id, (contact, info.text), taken);
        // A program with a gate says itself what becomes of the text of a session. Another turn
        // that starts meanwhile says nothing about it.
        let is_gated = self.gates_sessions() && info.is_session;
        let mut begun = (!is_gated).then(|| self.texts.taken_by_turn(&id));
        let call = self.session.prompt_until_taken(params, &mut begun);
        let result = self.unless_it_closes(call).await;
        if let Some(begun) = begun {
            let _ = begun.send(());
        }
        match result {
            // The program ended without a word on the text, so it is not done with it.
            Err(error) if error.kind == ErrorKind::NotRunning => Err(error),
            result => {
                self.texts.done(&id);
                result
            }
        }
    }
}

/// Who wrote a text, as the server says. The text itself can claim anything.
fn sender(info: &ContactInfo) -> Value {
    json!({
        "handle": info.handle,
        "title": info.title,
        "isSession": info.is_session,
        "approvalsOff": info.approvals_off,
    })
}
