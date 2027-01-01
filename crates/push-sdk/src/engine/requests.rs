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

    /// The server refused a request of the engine's own. It goes again when the server says;
    /// without a time, the next connection asks.
    pub(super) fn on_refused_request(&mut self, error: &v1::Error, now_ms: i64) {
        let what = error.request_id.and_then(|id| self.internal.remove(&id));
        tracing::info!(?what, code = ?error.code(), after = ?error.retry_after_s, "a listing failed");
        let after = error.retry_after_s.filter(|_| error.retryable);
        if let (Some(what), Some(after)) = (what, after) {
            self.later.retain(|(waiting, _)| *waiting != what);
            self.later.push((what, now_ms + i64::from(after) * 1000));
        }
    }

    /// Asks again what is due.
    pub(super) fn ask_later_ones(&mut self, now_ms: i64, out: &mut Vec<Body>) {
        let (due, waiting) = (self.later.drain(..)).partition(|(_, due)| *due <= now_ms);
        self.later = waiting;
        let due: Vec<(Internal, i64)> = due;
        for (what, _) in due {
            self.ask(what, out);
        }
    }

    /// When the next outbox row or request that waits for a retry is due, in milliseconds since
    /// the Unix epoch. It is later than `now_ms`: a request that is due already goes at once.
    pub fn retry_due(&self, now_ms: i64) -> Option<i64> {
        let row = self.shared.store().next_due().ok().flatten();
        let requests = self.later.iter().map(|(_, due)| (*due).max(now_ms + 1));
        requests.chain(row.filter(|due| *due > now_ms)).min()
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

#[cfg(test)]
mod tests {
    use push_proto::v1::{Error, ErrorCode};

    use super::super::tests::{Fixture, fixture};
    use super::*;

    fn contact_lists(out: &[Body]) -> Vec<u64> {
        let asked = out.iter().filter_map(|body| match body {
            Body::Request(v1::Request {
                request_id,
                body: Some(request::Body::ListContacts(_)),
            }) => Some(*request_id),
            _ => None,
        });
        asked.collect()
    }

    /// The contacts were asked for at 0, and the answer is this error.
    fn refused(retryable: bool, retry_after_s: Option<u32>) -> Fixture {
        let mut f = fixture();
        let mut out = Vec::new();
        f.engine.start(0, &mut out);
        let error = Error {
            code: ErrorCode::RateLimited.into(),
            retryable,
            request_id: Some(contact_lists(&out)[0]),
            retry_after_s,
            ..Error::default()
        };
        let mut out = Vec::new();
        let now = tokio::time::Instant::now();
        f.engine.on_frame(Body::Error(error), now, 1000, &mut out);
        assert!(contact_lists(&out).is_empty());
        f
    }

    #[test]
    fn a_list_over_the_limit_is_asked_for_again_when_the_server_says() {
        let mut f = refused(true, Some(7));
        assert_eq!(f.engine.retry_due(1000), Some(8000));
        assert_eq!(f.engine.retry_due(9000), Some(9001), "never forgotten");
        let mut out = Vec::new();
        f.engine.wake(7999, &mut out);
        assert!(contact_lists(&out).is_empty());

        f.engine.wake(8000, &mut out);

        assert_eq!(contact_lists(&out).len(), 1);
        assert_eq!(f.engine.retry_due(8000), None);
        f.engine.wake(9000, &mut out);
        assert_eq!(contact_lists(&out).len(), 1, "once");
    }

    #[test]
    fn a_list_refused_for_good_waits_for_the_next_connection() {
        for (retryable, after) in [(false, Some(7)), (true, None)] {
            assert_eq!(refused(retryable, after).engine.retry_due(1000), None);
        }
        let mut f = refused(true, Some(7));
        f.engine.stop();
        assert_eq!(f.engine.retry_due(1000), None);
    }
}
