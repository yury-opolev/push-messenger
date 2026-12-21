//! What the backend is told after a contact request.

use push_sdk::{ContactState, SdkError};

use crate::messenger::{Messenger, Peer};

/// Said when the agent asks again for a contact it already has: a refusal then is final.
const CHAT_CLOSED: &str =
    "You are contacts already. If your messages are refused, the chat is closed: do not try again.";

/// Asks `peer` for contact: the relationship after it, for the backend. It is read
/// before the request, to tell an old contact from a new one.
pub(super) async fn requested<M: Messenger + ?Sized>(
    messenger: &M,
    peer: &Peer,
) -> Result<String, SdkError> {
    let before = messenger.contact_state(peer.user_id).await;
    let state = messenger.request_contact(peer.user_id).await?;
    Ok(contact_detail(state, before, peer))
}

/// The relationship after a contact request, for the backend. `before` is what the
/// messenger knew of the peer before the request: the same sentence is used when it
/// could not tell.
pub(super) fn contact_detail(
    state: ContactState,
    before: Result<ContactState, SdkError>,
    peer: &Peer,
) -> String {
    let handle = &peer.handle;
    match state {
        ContactState::Accepted if !matches!(before, Ok(known) if known != ContactState::Accepted) => {
            CHAT_CLOSED.to_owned()
        }
        ContactState::Accepted => format!("@{handle} is a contact"),
        ContactState::Blocked => format!("@{handle} is blocked"),
        ContactState::RequestedIn => format!("@{handle} asked first; the owner decides"),
        ContactState::RequestedOut | ContactState::None => {
            format!("contact request sent to @{handle}")
        }
    }
}
