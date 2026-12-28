//! Video in a call: who takes it, the camera frames, the video line and what stays of it.

use serde_json::Value;
use uuid::Uuid;

use crate::calls::*;
use crate::ids::{DeviceId, UserId};

const NOW: i64 = 1_700_000_000_000;
const AUDIO: &str = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
const VIDEO: &str = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n";

/// The people and devices of one call.
struct People {
    caller: (UserId, DeviceId),
    callee: (UserId, DeviceId),
    /// Another ringing device of the callee.
    other: (UserId, DeviceId),
}

fn people() -> People {
    let callee = UserId::new();
    People {
        caller: (UserId::new(), DeviceId::new()),
        callee: (callee, DeviceId::new()),
        other: (callee, DeviceId::new()),
    }
}

impl People {
    fn ringing(&self, video: Video) -> CallRecord {
        let ringing = vec![self.callee.1, self.other.1];
        let (mut record, _) = start(
            Uuid::now_v7(),
            self.caller.0,
            self.caller.1,
            self.callee.0,
            AUDIO.into(),
            ringing,
            NOW,
            &Timing::default(),
        );
        record.video = video;
        record
    }

    /// The call answered by the callee's device, which can take video or not.
    fn active(&self, video: Video, is_able: bool) -> CallRecord {
        let answered = send(&self.ringing(video), self.callee, answer(self, is_able)).unwrap();
        answered.record.unwrap()
    }

    /// An audio call between two devices that take video.
    fn able(&self) -> CallRecord {
        self.active(Video::invited(false, true), true)
    }
}

fn send(
    record: &CallRecord,
    (user, _): (UserId, DeviceId),
    event: CallEvent,
) -> Result<Outcome, Refusal> {
    transition(record, Some(user), event, NOW + 1_000, &Timing::default())
}

fn answer(people: &People, video: bool) -> CallEvent {
    CallEvent::Accept {
        device: people.callee.1,
        answer: AUDIO.into(),
        video,
    }
}

fn camera((_, device): (UserId, DeviceId), is_on: bool) -> CallEvent {
    CallEvent::Camera { device, is_on }
}

fn renegotiate((_, device): (UserId, DeviceId), sdp: &str) -> CallEvent {
    CallEvent::Renegotiate {
        device,
        sdp: sdp.into(),
        offer: true,
    }
}

fn takes_video(outcome: &Outcome) -> bool {
    match outcome.deliveries.as_slice() {
        [Delivery::Accepted { takes_video, .. }, ..] => *takes_video,
        other => panic!("not an answer: {other:?}"),
    }
}

#[test]
fn a_call_takes_video_only_when_both_devices_do_and_a_repeated_answer_says_the_same() {
    for (caller, callee) in [(true, true), (true, false), (false, true), (false, false)] {
        let people = people();
        let ringing = people.ringing(Video::invited(false, caller));

        let answered = send(&ringing, people.callee, answer(&people, callee)).unwrap();
        assert_eq!(takes_video(&answered), caller && callee);

        // The repeated frame comes over a connection that says the opposite.
        let record = answered.record.unwrap();
        let again = send(&record, people.callee, answer(&people, !callee)).unwrap();
        assert_eq!(takes_video(&again), caller && callee);
        assert!(!again.changed);
    }
}

#[test]
fn a_change_of_the_camera_goes_to_the_other_party_and_a_repeated_state_only_counts() {
    let people = people();
    let mut record = people.able();
    let steps = [
        (people.caller, false, None),
        (people.caller, true, Some(people.callee)),
        (people.caller, true, None),
        (people.callee, true, Some(people.caller)),
        (people.caller, false, Some(people.callee)),
    ];
    for (from, is_on, relayed_to) in steps {
        let outcome = send(&record, from, camera(from, is_on)).unwrap();
        let expected = relayed_to.map(|(user, to)| Delivery::Camera { user, to, is_on });
        assert_eq!(outcome.deliveries, expected.into_iter().collect::<Vec<_>>());
        assert!(outcome.changed, "every frame counts");
        record = outcome.record.unwrap();
    }
    assert_eq!(
        (record.video.caller.frames, record.video.callee.frames),
        (4, 1)
    );
    assert!(!record.video.caller.is_on && record.video.callee.is_on);
}

#[test]
fn a_camera_needs_an_active_call_with_video_and_a_party_device() {
    let people = people();
    let ringing = people.ringing(Video::invited(true, true));
    for from in [people.caller, people.callee] {
        let refused = send(&ringing, from, camera(from, true));
        assert_eq!(refused, Err(Refusal::NotFound));
    }
    let active = people.able();
    let refused = send(&active, people.other, camera(people.other, true));
    assert_eq!(refused, Err(Refusal::NotFound));

    let sound_only = people.active(Video::invited(true, true), false);
    for from in [people.caller, people.callee] {
        for is_on in [true, false] {
            let refused = send(&sound_only, from, camera(from, is_on));
            assert_eq!(refused, Err(Refusal::NoVideo));
        }
    }
}

#[test]
fn each_side_has_two_hundred_camera_frames() {
    let people = people();
    let mut record = people.able();
    for _ in 0..200 {
        let outcome = send(&record, people.caller, camera(people.caller, true)).unwrap();
        record = outcome.record.unwrap();
    }
    let over = send(&record, people.caller, camera(people.caller, false));
    assert_eq!(over, Err(Refusal::Limit));
    assert!(send(&record, people.callee, camera(people.callee, true)).is_ok());
}

#[test]
fn a_video_line_needs_two_sides_that_take_video() {
    let people = people();
    let able = people.able();
    for from in [people.caller, people.callee] {
        let outcome = send(&able, from, renegotiate(from, VIDEO)).unwrap();
        assert!(matches!(
            outcome.deliveries.as_slice(),
            [Delivery::Renegotiate { sdp, .. }] if sdp == VIDEO
        ));
    }

    let caller_only = people.active(Video::invited(true, true), false);
    let callee_only = people.active(Video::invited(false, false), true);
    let ringing = people.ringing(Video::invited(true, true));
    for record in [&caller_only, &callee_only, &ringing] {
        let refused = send(record, people.caller, renegotiate(people.caller, VIDEO));
        assert_eq!(refused, Err(Refusal::NoVideo));
    }
    let audio = renegotiate(people.caller, AUDIO);
    assert!(send(&caller_only, people.caller, audio.clone()).is_ok());
    assert_eq!(send(&ringing, people.caller, audio), Err(Refusal::NotFound));
}

#[test]
fn a_renegotiation_may_hold_one_video_line_and_the_first_offer_none() {
    assert_eq!(check_sdp(VIDEO), Err(CallInputError::Video));
    assert_eq!(check_sdp_with_video(AUDIO), Ok(()));
    assert_eq!(check_sdp_with_video(VIDEO), Ok(()));
    assert_eq!(check_sdp_with_video(&VIDEO.replace("\r\n", "\n")), Ok(()));

    let two = format!("{VIDEO}m=video 9 UDP/TLS/RTP/SAVPF 97\r\n");
    assert_eq!(check_sdp_with_video(&two), Err(CallInputError::Video));
    let data = format!("{VIDEO}m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n");
    assert_eq!(
        check_sdp_with_video(&data),
        Err(CallInputError::NotAudio("application".into()))
    );
    let silent = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n";
    assert_eq!(
        check_sdp_with_video(silent),
        Err(CallInputError::NotSdp("no audio media"))
    );
}

#[test]
fn a_device_that_comes_back_learns_the_other_camera() {
    let people = people();
    let view = |record: &CallRecord, (user, device)| sync_view(record, user, device, NOW).unwrap();
    let on = send(&people.able(), people.caller, camera(people.caller, true)).unwrap();
    let record = on.record.unwrap();
    assert!(view(&record, people.callee).peer_camera_on);
    assert!(!view(&record, people.caller).peer_camera_on);

    let ringing = people.ringing(Video::invited(true, true));
    for viewer in [people.caller, people.callee] {
        let seen = view(&ringing, viewer);
        assert!(seen.is_video && !seen.peer_camera_on);
    }
    assert!(!view(&record, people.callee).is_video, "started with sound");
}

#[test]
fn a_view_says_when_video_is_possible() {
    let people = people();
    let takes = |record: &CallRecord, (user, device)| {
        sync_view(record, user, device, NOW).unwrap().takes_video
    };
    for is_able in [true, false] {
        let ringing = people.ringing(Video::invited(false, is_able));
        assert_eq!(takes(&ringing, people.callee), is_able);
        assert!(!takes(&ringing, people.caller), "nobody answered yet");

        for callee in [true, false] {
            let active = people.active(Video::invited(false, is_able), callee);
            for viewer in [people.caller, people.callee] {
                assert_eq!(takes(&active, viewer), is_able && callee);
            }
        }
    }
}

#[test]
fn the_history_says_video_for_a_video_call_and_for_a_camera_that_was_on_for_a_moment() {
    let people = people();
    let mut record = people.able();
    assert_eq!(record.video.kind(), MediaKind::Audio);
    let off = send(&record, people.callee, camera(people.callee, false)).unwrap();
    assert_eq!(off.record.unwrap().video.kind(), MediaKind::Audio);
    for is_on in [true, false] {
        let next = send(&record, people.callee, camera(people.callee, is_on)).unwrap();
        record = next.record.unwrap();
    }
    assert_eq!(record.video.kind(), MediaKind::Video);
    let started = people.ringing(Video::invited(true, true));
    assert_eq!(started.video.kind(), MediaKind::Video);

    let rows = ended_rows(
        record.call_id,
        record.caller,
        record.callee,
        NOW,
        None,
        NOW,
        EndReason::Missed,
        false,
    );
    assert!(rows.iter().all(|row| row.media == MediaKind::Audio));
    let rows = rows_of_kind(rows, MediaKind::Video);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.media == MediaKind::Video));
}

/// Replicas of two versions read each other's records during an update.
#[test]
fn a_record_from_before_video_reads_as_a_call_without_it() {
    let people = people();
    let mut json = serde_json::to_value(people.able()).unwrap();
    let Value::Object(fields) = &mut json else {
        panic!("a record is an object");
    };
    fields.remove("video").expect("the record holds it");

    let old: CallRecord = serde_json::from_value(json).unwrap();

    assert_eq!(old.video, Video::default());
    let refused = send(&old, people.caller, camera(people.caller, true));
    assert_eq!(refused, Err(Refusal::NoVideo));
}
