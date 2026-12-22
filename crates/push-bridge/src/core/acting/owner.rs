//! Actions that reach the owner's chat: a note, or a message to the owner.

use super::super::Core;
use crate::actions::ActionResult;
use crate::messenger::Messenger;
use crate::render::formatted_bodies;

impl<M: Messenger> Core<M> {
    /// `notify_owner`: a note titled with the backend's name in the owner's chat, as its
    /// background messages are.
    pub(in crate::core) fn notify_owner(&self, text: &str) -> ActionResult {
        let bodies = formatted_bodies(Some(&self.name), text, self.format);
        if bodies.iter().all(|body| self.send_rich(body).is_some()) {
            ActionResult::done("the owner was notified")
        } else {
            ActionResult::failed("the note could not be sent")
        }
    }

    /// `send_message` to the owner: a reply in the owner's chat.
    pub(in crate::core) fn send_to_owner(&self, text: &str) -> ActionResult {
        let bodies = formatted_bodies(None, text, self.format);
        if bodies.iter().all(|body| self.send_rich(body).is_some()) {
            ActionResult::done("sent to the owner").with_conversation(self.conversation.to_string())
        } else {
            ActionResult::failed("the message could not be sent")
        }
    }
}
