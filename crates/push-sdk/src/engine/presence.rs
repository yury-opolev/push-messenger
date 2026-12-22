//! What the engine learns of the user's own presence sharing.

use push_domain::UserId;

use super::Shared;

impl Shared {
    /// Records the presence sharing setting of `user` that the server answered.
    pub fn learned_presence_sharing(&self, user: UserId, share: bool) {
        *self
            .presence_sharing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((user, share));
    }

    /// Whether a presence change of `about` is dropped: the signed-in user is known to
    /// hide their presence, and `about` is someone else. The opt-out is reciprocal, but an
    /// announcement the server computed just before the hide committed can still arrive.
    pub(super) fn drops_presence_of(&self, about: UserId) -> bool {
        let learned = *self
            .presence_sharing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match learned {
            Some((hider, false)) if hider != about => {
                // A setting learned for another user (signed out since) does not count.
                self.store().owner().ok().flatten() == Some(hider)
            }
            _ => false,
        }
    }
}
