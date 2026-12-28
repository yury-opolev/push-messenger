//! What a notification about a call says. This is the only description of it, for the page too.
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
//! video       true when the call was started as a video call; absent for an audio call
//! who         tells this device who calls, see `web_push::who`
//! expires_at  milliseconds since 1970. After this the notification is of no more use.
//! ```
//!
//! It is JSON, encrypted for the one device, and filled up to the same size every time, so the push
//! service cannot tell a video call from an audio call either. It never
//! holds a name, a handle or the id of a person, a device, a call or a conversation. The push
//! service sees only a topic, so that an end replaces a ring that still waits: a hash of the random
//! id with the key of the device. So each device has another topic, and nobody without the key can
//! tell that two of them belong together.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use push_domain::calls::CallRecord;
use push_domain::{UserId, WhoKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;

use crate::web_push::names::{self, ID_BYTES};
use crate::web_push::send::Topic;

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
        names::topic(&self.0, key)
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

/// What a notification says about the call itself.
#[derive(Debug, Clone, Copy)]
pub(super) struct Facts {
    pub(super) caller: UserId,
    /// It was started as a video call.
    pub(super) is_video: bool,
}

impl Facts {
    pub(super) fn of(record: &CallRecord) -> Self {
        Self {
            caller: record.caller,
            is_video: record.video.started,
        }
    }
}

/// The text of the notification.
pub(super) fn notice(
    id: &NoticeId,
    news: News,
    who: &str,
    is_video: bool,
    expires_at_ms: i64,
) -> Vec<u8> {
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
    if is_video {
        notice["video"] = true.into();
    }
    notice.to_string().into_bytes()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn read(news: News) -> Value {
        read_call(news, false)
    }

    fn read_call(news: News, is_video: bool) -> Value {
        let id = NoticeId::parse("q83vEjRWeJCrze8SNFZ4kA").unwrap();
        let text = notice(&id, news, "O3hcvsVn7p-UwlC8gMs4nQ", is_video, 1_700);
        serde_json::from_slice(&text).unwrap()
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
    fn a_video_call_says_so_when_it_rings_and_when_it_is_over() {
        for news in [News::Rings, News::Over(Ending::Missed)] {
            let mut video = read_call(news, true);
            assert_eq!(video["video"], true);
            video.as_object_mut().unwrap().remove("video");
            assert_eq!(video, read(news), "nothing else differs");
        }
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
