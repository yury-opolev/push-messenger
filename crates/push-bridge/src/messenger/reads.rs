//! The read positions the core marked on a [`TestMessenger`].

use push_sdk::{ConversationId, SdkError};

use super::TestMessenger;

impl TestMessenger {
    /// The read positions marked so far, in order.
    pub fn reads(&self) -> Vec<(ConversationId, i64)> {
        self.lock().reads.clone()
    }

    /// [`super::Messenger::mark_read`], failing when the test says so (`mark_read`).
    pub(super) fn record_read(
        &self,
        conversation: ConversationId,
        seq: i64,
    ) -> Result<(), SdkError> {
        if let Some(error) = self.failure("mark_read") {
            return Err(error);
        }
        self.lock().reads.push((conversation, seq));
        Ok(())
    }
}
