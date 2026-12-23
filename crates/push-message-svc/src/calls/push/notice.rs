//! What a notification says. This is the only description of it, for the page too.
//!
//! ```text
//! v           1
//! kind        "ring": somebody calls.  "ended": the call no longer rings.
//! reason      only with "ended":
//!             "missed"    nobody answered in time, or the caller gave up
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
//! service sees the random id, as the topic, so that an end replaces a ring that still waits.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;

use crate::web_push::send::Topic;

const ID_BYTES: usize = 16;

/// The random id of the notifications of one call. It says nothing about the call.
#[derive(Clone)]
pub(super) struct NoticeId {
    text: String,
    topic: Topic,
}

impl NoticeId {
    /// A new id, or nothing without random numbers.
    pub(super) fn random() -> Option<Self> {
        let mut bytes = [0; ID_BYTES];
        SystemRandom::new().fill(&mut bytes).ok()?;
        Self::parse(URL_SAFE_NO_PAD.encode(bytes))
    }

    pub(super) fn parse(text: String) -> Option<Self> {
        let topic = Topic::new(&text).ok()?;
        Some(Self { text, topic })
    }

    pub(super) fn as_str(&self) -> &str {
        &self.text
    }

    pub(super) fn topic(&self) -> &Topic {
        &self.topic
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
        "id": id.as_str(),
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
        let id = NoticeId::parse("q83vEjRWeJCrze8SNFZ4kA".to_owned()).unwrap();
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

        assert_eq!(one.as_str().len(), 22);
        assert_ne!(one.as_str(), other.as_str());
        assert!(NoticeId::parse(String::new()).is_none());
    }
}
