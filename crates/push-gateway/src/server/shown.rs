//! What a connection's client shows of a frame.

use push_proto::v1::frame::Body;

use super::Connected;

impl Connected {
    /// `body` as this connection may see it: without what its client does not show.
    pub(super) fn shown(&self, body: Body) -> Body {
        self.shown.apply(body)
    }

    /// Whether `body` goes to this connection at all.
    pub(super) fn takes(&self, body: &Body) -> bool {
        self.session.forwards(body) && self.shown.takes(body)
    }
}
