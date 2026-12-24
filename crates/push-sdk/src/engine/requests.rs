//! The engine's own requests.

use push_proto::v1::frame::Body;
use push_proto::v1::{self, ListContacts, ListConversations, request};

use super::{Engine, Internal};

impl Engine {
    pub(super) fn ask(&mut self, what: Internal, out: &mut Vec<Body>) {
        let body = match what {
            // Hidden ones too: the store keeps the flag, and the app decides.
            Internal::Conversations => request::Body::ListConversations(ListConversations {
                changed_since: None,
                include_hidden: true,
            }),
            Internal::Contacts => request::Body::ListContacts(ListContacts {}),
            Internal::Reactions => return self.catch_up_reactions(out),
        };
        let request_id = self.request(what, body, out);
        self.audit.ask(request_id);
    }

    /// Sends a request of the engine's own; its id.
    pub(super) fn request(
        &mut self,
        what: Internal,
        body: request::Body,
        out: &mut Vec<Body>,
    ) -> u64 {
        let request_id = self.next_internal;
        self.next_internal += 1;
        self.internal.insert(request_id, what);
        out.push(Body::Request(v1::Request {
            request_id,
            body: Some(body),
        }));
        request_id
    }

    /// Lists the conversations again, once the listing in flight is answered.
    pub(super) fn relist(&mut self, out: &mut Vec<Body>) {
        if self
            .internal
            .values()
            .any(|what| *what == Internal::Conversations)
        {
            self.relist = true;
        } else {
            self.ask(Internal::Conversations, out);
        }
    }
}
