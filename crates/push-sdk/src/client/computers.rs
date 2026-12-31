//! The agent of a computer's session (docs/computers.md): its sign-in, and the other sessions of
//! its owner.

use super::proof::Proof;
use super::{Account, Client};
use crate::SdkError;
use crate::auth::Platform;
use crate::computers::{OtherSession, SessionSignIn};

impl Client {
    /// Signs the agent of a session in, on a new device. The first call for a session makes the
    /// agent. After the session's maximum age the SDK reports `SignedOut`: call this again. Then
    /// call [`Client::connect`], and [`Client::sign_out`] at the end, which removes the device.
    ///
    /// The server names why it refuses: `owner_sign_in_needed`, `computer_disconnected`,
    /// `computer_expired`, `not_connected` or `session_limit`.
    pub async fn sign_in_session(
        &self,
        session: SessionSignIn,
        device_name: &str,
        platform: Platform,
    ) -> Result<Account, SdkError> {
        self.sign_in_with(Proof::Session(session), device_name, platform)
            .await
    }

    /// Whether messages, edits or deletes of this client still wait for the server. A program
    /// that ends reads this: [`Client::sign_out`] erases them.
    pub fn has_unsent(&self) -> Result<bool, SdkError> {
        self.inner.shared.store().has_unsent()
    }

    /// Whether the session works without its owner's approval, for the messages queued from now on:
    /// another agent of the owner reads it with a text ([`crate::Message::approvals_off`]). The
    /// server drops it in every other chat, and from everybody who is not the agent of a session.
    /// Messages already queued keep what was so then.
    pub fn state_approvals(&self, are_off: bool) {
        self.inner.shared.store().state_approvals(Some(are_off));
    }

    /// The other sessions of the owner that are not archived, for the agent of a session;
    /// `not_found` for everybody else.
    pub async fn other_sessions(&self) -> Result<Vec<OtherSession>, SdkError> {
        let inner = self.inner.clone();
        self.run(async move {
            let session = inner.credentials.fresh().await?;
            inner.auth.other_sessions(&session.access_token).await
        })
        .await
    }
}
