//! The frames about reactions.

use push_proto::internal::v1::notification::Kind;
use push_proto::v1::frame::Body;

/// The frame a notification about reactions becomes; none for any other notification.
pub(crate) fn frame(kind: Kind) -> Option<Body> {
    match kind {
        Kind::ReactionChanged(event) => Some(Body::ReactionEvent(event)),
        Kind::ReactionsSeen(seen) => Some(Body::ReactionsSeen(seen)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use push_proto::internal::v1::EntriesAvailable;

    use super::*;

    #[test]
    fn only_notifications_about_reactions_become_a_frame() {
        let changed = frame(Kind::ReactionChanged(Default::default()));
        assert_eq!(changed, Some(Body::ReactionEvent(Default::default())));
        let seen = frame(Kind::ReactionsSeen(Default::default()));
        assert_eq!(seen, Some(Body::ReactionsSeen(Default::default())));
        let ring = Kind::EntriesAvailable(EntriesAvailable {});
        assert_eq!(frame(ring), None);
    }
}
