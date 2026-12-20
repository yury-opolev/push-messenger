use super::Client;
use crate::SdkError;
use crate::model::Conversation;

impl Client {
    /// Visible cached conversations, most recently changed first.
    pub fn conversations(&self) -> Result<Vec<Conversation>, SdkError> {
        self.conversations_with(false)
    }

    /// Cached conversations, including hidden ones when requested. History is retained.
    pub fn conversations_with(&self, include_hidden: bool) -> Result<Vec<Conversation>, SdkError> {
        Ok(self
            .inner
            .shared
            .store()
            .conversations()?
            .into_iter()
            .filter(|conversation| include_hidden || !conversation.hidden)
            .collect())
    }
}
