//! Request frames as the gateway passes them on, for the tests.

use push_domain::UserId;
use push_proto::id_bytes;
use push_proto::internal::v1::RequestCall;
use push_proto::v1::{self, request};

/// A request of `user` with this number, from a client that does not show unseen reactions.
pub(crate) fn request_call(
    user: UserId,
    request_id: u64,
    body: Option<request::Body>,
) -> RequestCall {
    RequestCall {
        user_id: id_bytes(user.0),
        request: Some(v1::Request { request_id, body }),
        shows_unseen_reactions: false,
        knows_contact_refusals: true,
    }
}
