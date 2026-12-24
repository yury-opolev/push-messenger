//! What a connection's client shows of a frame.

use push_proto::id_bytes;
use push_proto::internal::v1::RequestCall;
use push_proto::v1::Request;
use push_proto::v1::frame::Body;

use super::Connected;

impl Connected {
    /// `body` as this connection may see it: without what its client does not show.
    pub(super) fn shown(&self, body: Body) -> Body {
        self.shown.apply(body)
    }

    /// The client's request for message-svc, with what the client shows of the answer.
    pub(super) fn request_call(&self, request: Request) -> RequestCall {
        RequestCall {
            user_id: id_bytes(self.user),
            request: Some(request),
            shows_unseen_reactions: self.shown.reactions_seen,
        }
    }

    /// Whether `body` goes to this connection at all.
    pub(super) fn takes(&self, body: &Body) -> bool {
        self.session.forwards(body) && self.shown.takes(body)
    }
}
