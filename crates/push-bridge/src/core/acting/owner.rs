//! Actions that reach the owner's chat: a note, or a message to the owner.

use super::super::Core;
use super::super::agent_sends::Asked;
use crate::actions::ActionResult;
use crate::messenger::Messenger;
use crate::render::formatted_bodies;

impl<M: Messenger> Core<M> {
    /// `notify_owner`: a note titled with the backend's name in the owner's chat, as its
    /// background messages are.
    pub(in crate::core) fn notify_owner(&mut self, text: &str, asked: Asked) {
        let bodies = formatted_bodies(Some(&self.name), text, self.format);
        let done = ActionResult::done("the owner was notified");
        self.deliver_to_owner(&bodies, done, "the note could not be sent", asked);
    }

    /// `send_message` to the owner: a reply in the owner's chat.
    pub(in crate::core) fn send_to_owner(&mut self, text: &str, asked: Asked) {
        let bodies = formatted_bodies(None, text, self.format);
        let done = ActionResult::done("sent to the owner");
        self.deliver_to_owner(&bodies, done, "the message could not be sent", asked);
    }
}
