//! Why the bridge ends.

use push_sdk::SdkError;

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
