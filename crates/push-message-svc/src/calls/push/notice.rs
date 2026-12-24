//! What a notification says. This is the only description of it, for the page too.
//!
//! ```text
//! v           1
//! kind        "ring": somebody calls.  "ended": the call no longer rings.
//! reason      only with "ended":
//!             "missed"    nobody answered in time, or the caller gave up or lost the connection
//!             "answered"  another device of this person answered
//!             "ended"     anything else, such as a call that was declined, and a missed call
//!                         on a device that does not want to hear of missed calls
//! id          a random value. The ring and the end of one call have the same.
//! who         tells this device who calls, see `web_push::who`
//! expires_at  milliseconds since 1970. After this the notification is of no more use.
//! ```
//!
//! It is JSON, encrypted for the one device, and filled up to the same size every time. It never
//! holds a name, a handle or the id of a person, a device, a call or a conversation. The push
//! service sees only a topic, so that an end replaces a ring that still waits: a hash of the random
//! id with the key of the device. So each device has another topic, and nobody without the key can
//! tell that two of them belong together.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use push_domain::WhoKey;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;

use crate::web_push::send::Topic;

const ID_BYTES: usize = 16;
/// Separates the hash of a topic from any other use of the key.
const TOPIC_DOMAIN: &[u8] = b"push-messenger:topic:v1\0";

/// The random id of the notifications of one call. It says nothing about the call.
#[derive(Clone, Copy)]
pub(super) struct NoticeId([u8; ID_BYTES]);

impl NoticeId {
    /// A new id, or nothing without random numbers.
    pub(super) fn random() -> Option<Self> {
        let mut bytes = [0; ID_BYTES];
        SystemRandom::new().fill(&mut bytes).ok()?;
        Some(Self(bytes))
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        bytes.try_into().ok().map(Self)
    }

    pub(super) fn text(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    /// What the push service sees of this id at the device that has `key`.
    pub(super) fn topic(&self, key: &WhoKey) -> Topic {
        let mut context = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, &key.0));
        context.update(TOPIC_DOMAIN);
        context.update(&self.0);
        Topic::from_hash(context.sign().as_ref())
    }
}

/// Why a call no longer rings on the devices that got a ring push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ending {
    Missed,
    Answered,
    Ended,
}

impl Ending {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Missed => "missed",
            Self::Answered => "answered",
            Self::Ended => "ended",
        }
    }

    /// The reason with this name. An unknown one, from a newer version, still ends the ringing.
    pub(super) fn from_name(name: &str) -> Self {
        match name {
            "missed" => Self::Missed,
            "answered" => Self::Answered,
            _ => Self::Ended,
        }
    }
}

/// What happened to the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum News {
    Rings,
    Over(Ending),
}

/// The text of the notification.
pub(super) fn notice(id: &NoticeId, news: News, who: &str, expires_at_ms: i64) -> Vec<u8> {
    let mut notice = json!({
        "v": 1,
        "kind": "ring",
        "id": id.text(),
        "who": who,
        "expires_at": expires_at_ms,
    });
    if let News::Over(ending) = news {
        notice["kind"] = "ended".into();
        notice["reason"] = ending.as_str().into();
    }
    notice.to_string().into_bytes()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn read(news: News) -> Value {
        let id = NoticeId::parse("q83vEjRWeJCrze8SNFZ4kA").unwrap();
        serde_json::from_slice(&notice(&id, news, "O3hcvsVn7p-UwlC8gMs4nQ", 1_700)).unwrap()
    }

    #[test]
    fn a_ring_holds_these_fields_and_no_others() {
        assert_eq!(
            read(News::Rings),
            json!({
                "v": 1,
                "kind": "ring",
                "id": "q83vEjRWeJCrze8SNFZ4kA",
                "who": "O3hcvsVn7p-UwlC8gMs4nQ",
                "expires_at": 1_700,
            })
        );
    }

    #[test]
    fn an_end_also_says_why() {
        for (ending, reason) in [
            (Ending::Missed, "missed"),
            (Ending::Answered, "answered"),
            (Ending::Ended, "ended"),
        ] {
            let read = read(News::Over(ending));
            assert_eq!(read["kind"], "ended");
            assert_eq!(read["reason"], reason);
            assert_eq!(read.as_object().unwrap().len(), 6);
            assert_eq!(Ending::from_name(reason), ending);
        }
        assert_eq!(Ending::from_name("from a newer version"), Ending::Ended);
    }

    #[test]
    fn each_id_is_new_and_random() {
        let (one, other) = (NoticeId::random().unwrap(), NoticeId::random().unwrap());

        assert_eq!(one.text().len(), 22);
        assert_ne!(one.text(), other.text());
        let read = NoticeId::parse(&one.text()).unwrap();
        assert_eq!(read.text(), one.text());
        for wrong in ["", "q83v", "not base64url!"] {
            assert!(NoticeId::parse(wrong).is_none(), "{wrong}");
        }
    }
}
