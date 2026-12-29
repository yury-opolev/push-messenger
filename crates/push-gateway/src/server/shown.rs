//! What a connection's client shows of a frame.

use push_proto::id_bytes;
use push_proto::internal::v1::{CallDeviceRequest, CallRequest, RequestCall};
use push_proto::v1::Request;
use push_proto::v1::frame::Body;

use super::Connected;
use crate::session::CallFrame;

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
            knows_contact_refusals: self.shown.contact_refusals,
        }
    }

    /// The client's call frame for message-svc.
    pub(super) fn call_request(&self, frame: CallFrame) -> CallRequest {
        CallRequest {
            user_id: id_bytes(self.user),
            device_id: id_bytes(self.device),
            frame: Some(frame.into()),
            video_active: self.shown.video,
        }
    }

    /// The connection's entry in message-svc's call registry.
    pub(super) fn call_device(&self) -> CallDeviceRequest {
        CallDeviceRequest {
            user_id: id_bytes(self.user),
            device_id: id_bytes(self.device),
            connection_id: id_bytes(self.connection),
            video_active: self.shown.video,
        }
    }

    /// Whether `body` goes to this connection at all.
    pub(super) fn takes(&self, body: &Body) -> bool {
        self.session.forwards(body) && self.shown.takes(body)
    }
}
