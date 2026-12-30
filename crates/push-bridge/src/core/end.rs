//! Why the bridge ends.

use push_sdk::{ConversationId, SdkError, UserId};

use crate::messenger::Messenger;

/// Why the bridge stopped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BridgeError {
    /// The agent's owner or conversation could not be found at the start.
    #[error("messenger: {0}")]
    Messenger(SdkError),
    /// The messenger's credentials are no longer accepted: sign in again.
    #[error("signed out")]
    SignedOut,
    /// The server removed this device.
    #[error("this device was removed")]
    DeviceRemoved,
    /// Another copy of the bridge's data took over the connection.
    #[error("the bridge's data was opened elsewhere")]
    OpenedElsewhere,
    /// The session is attached to another program.
    #[error("the session is open in another program")]
    SessionInUse,
    /// The messenger's events ended.
    #[error("the messenger's events ended")]
    Closed,
}

/// The agent's owner, and their chat; `known` when somebody asked for it already.
pub(super) async fn chat_of<M: Messenger>(
    messenger: &M,
    known: Option<(UserId, ConversationId)>,
) -> Result<(UserId, ConversationId), BridgeError> {
    if let Some(known) = known {
        return Ok(known);
    }
    let owner = messenger.owner().await.map_err(BridgeError::Messenger)?;
    let chat = messenger.direct(owner).await;
    Ok((owner, chat.map_err(BridgeError::Messenger)?))
}
