//! What the backend is told after a contact request.

use push_sdk::{ContactState, SdkError};

use crate::messenger::{Messenger, Peer};

/// Said when the agent asks again for a contact it already has: a refusal then is final.
const CHAT_CLOSED: &str = "You are contacts already. If your next message is refused too, the chat is closed: do not try again.";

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
fn contact_detail(
    state: ContactState,
    before: Result<ContactState, SdkError>,
    peer: &Peer,
) -> String {
    let handle = &peer.handle;
    match state {
        ContactState::Accepted if matches!(before, Ok(ContactState::Accepted) | Err(_)) => {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> Peer {
        Peer {
            user_id: push_sdk::UserId::new(),
            handle: "bob".into(),
            agent: false,
            owner: None,
            name: String::new(),
            is_session: false,
            connected_since_ms: None,
        }
    }

    fn detail(before: Result<ContactState, SdkError>) -> String {
        contact_detail(ContactState::Accepted, before, &peer())
    }

    #[test]
    fn a_new_contact_is_told_so() {
        for earlier in [
            ContactState::None,
            ContactState::RequestedOut,
            ContactState::RequestedIn,
        ] {
            assert_eq!(detail(Ok(earlier)), "@bob is a contact", "{earlier:?}");
        }
    }

    #[test]
    fn an_old_contact_or_an_unknown_state_is_told_the_chat_is_closed() {
        assert_eq!(detail(Ok(ContactState::Accepted)), CHAT_CLOSED);
        assert_eq!(detail(Err(SdkError::Offline)), CHAT_CLOSED);
    }

    #[test]
    fn the_other_answers_ignore_the_earlier_state() {
        let say = |state| contact_detail(state, Ok(ContactState::Accepted), &peer());
        assert_eq!(say(ContactState::Blocked), "@bob is blocked");
        assert_eq!(
            say(ContactState::RequestedIn),
            "@bob asked first; the owner decides"
        );
        assert_eq!(say(ContactState::None), "contact request sent to @bob");
        assert_eq!(
            say(ContactState::RequestedOut),
            "contact request sent to @bob"
        );
    }
}
