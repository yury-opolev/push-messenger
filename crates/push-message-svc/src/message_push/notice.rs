//! What a notification about a new message or a session says. This is the only description of it, for the page
//! too.
//!
//! ```text
//! v           1
//! kind        "message": there is something new in a conversation
//!             "session_question": a session of the person waits for an answer
//!             "session_finished": a session of the person ended its work
//! id          stands for the conversation on this one device, see below
//! who         tells this device who wrote or which session it is, see `web_push::who`
//! expires_at  milliseconds since 1970, 24 hours after the message or the end of work
//! ```
//!
//! It holds no text, no name, no number of messages and no id of a person or a conversation. As
//! every notification, it is encrypted and filled up to one size. The push service sees only a
//! topic, so that a push that still waits is replaced by the next one of the conversation. Questions
//! and ends of work have a topic of their own: a message does not replace them there.
//!
//! An app that did not send a choice about sessions does not know their kinds. It gets "message".
//!
//! # The id
//!
//! ```text
//! id = base64url( first 16 bytes of HMAC-SHA-256( key, message ) )      22 characters, no "="
//!
//! key      the 32 bytes of who_key
//! message  the 25 bytes of the ASCII text  push-messenger:message:v1
//!          one zero byte
//!          the 16 bytes of the conversation id: the UUID in the order it is written
//! ```
//!
//! It is the same for each of the three kinds in a conversation, and differs between two devices.
//!
//! ```text
//! who_key          AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8      the bytes 00 01 02 ... 1f
//! conversation id  0190e2a0-0000-7000-8000-000000000002
//! id               iEgTuK5M58XxWIhMZ_hLEw
//! ```

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use push_domain::{ConversationId, WhoKey};
use ring::hmac;
use serde_json::json;

use crate::web_push::counters::About;
use crate::web_push::names::{self, ID_BYTES};
use crate::web_push::send::Topic;

/// Separates this hash from any other use of the key.
const DOMAIN: &[u8] = b"push-messenger:message:v1\0";
/// The same for what makes the topic of questions and ends of work.
const SESSION_DOMAIN: &[u8] = b"push-messenger:session:v1\0";

/// Stands for a conversation on one device.
pub(super) struct NoticeId([u8; ID_BYTES]);

impl NoticeId {
    /// The id of `conversation` on the device that has `key`.
    pub(super) fn new(key: &WhoKey, conversation: ConversationId) -> Self {
        Self::within(DOMAIN, key, conversation)
    }

    fn within(domain: &[u8], key: &WhoKey, conversation: ConversationId) -> Self {
        let mut context = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, &key.0));
        context.update(domain);
        context.update(conversation.0.as_bytes());
        let hash = context.sign();
        Self(std::array::from_fn(|index| hash.as_ref()[index]))
    }

    /// The text of the notification.
    pub(super) fn notice(&self, kind: &str, who: &str, expires_at_ms: i64) -> Vec<u8> {
        let notice = json!({
            "v": 1,
            "kind": kind,
            "id": URL_SAFE_NO_PAD.encode(self.0),
            "who": who,
            "expires_at": expires_at_ms,
        });
        notice.to_string().into_bytes()
    }
}

/// What the push service sees of a push about `about` and `conversation` at the device that has
/// `key`.
pub(super) fn topic(about: About, key: &WhoKey, conversation: ConversationId) -> Topic {
    let domain = match about {
        About::SessionQuestions | About::SessionFinished => SESSION_DOMAIN,
        About::Calls | About::Messages => DOMAIN,
    };
    names::topic(&NoticeId::within(domain, key, conversation).0, key)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// The values in the description above. A client has the same test, so do not change them.
    #[test]
    fn the_fixed_test_values() {
        let conversation = "0190e2a0-0000-7000-8000-000000000002".parse().unwrap();
        let counting = WhoKey(std::array::from_fn(|index| index as u8));

        for (key, id) in [
            (counting, "iEgTuK5M58XxWIhMZ_hLEw"),
            (WhoKey([255; 32]), "Z64rf4V9IW5f3gYXhl3y0g"),
        ] {
            let notice = NoticeId::new(&key, conversation).notice(
                "message",
                "O3hcvsVn7p-UwlC8gMs4nQ",
                1_700,
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&notice).unwrap(),
                json!({
                    "v": 1,
                    "kind": "message",
                    "id": id,
                    "who": "O3hcvsVn7p-UwlC8gMs4nQ",
                    "expires_at": 1_700,
                })
            );
        }
    }
}
