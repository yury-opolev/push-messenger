//! Video in calls: who may start it, who learns of it, the cameras and what the history keeps.

use push_domain::calls::MediaKind;
use push_proto::v1::{CallCamera, CallMedia, CallRenegotiate, CallSdpType};

use super::*;

const AUDIO: i32 = CallMedia::Audio as i32;
const VIDEO: i32 = CallMedia::Video as i32;

/// A device and whether its connection can show video.
#[derive(Clone, Copy)]
struct Peer {
    party: Party,
    is_able: bool,
}

fn able(party: Party) -> Peer {
    Peer {
        party,
        is_able: true,
    }
}

fn sound_only(party: Party) -> Peer {
    Peer {
        party,
        is_able: false,
    }
}

fn with_video(sdp: &str) -> String {
    format!("{sdp}m=video 9 UDP/TLS/RTP/SAVPF 96\r\n")
}

fn call_invite(call: Uuid, to: UserId, media: &[i32]) -> v1::CallInvite {
    v1::CallInvite {
        call_id: id_bytes(call),
        callee_user_id: id_bytes(to.0),
        offer_sdp: OFFER.to_owned(),
        media: media.to_vec(),
    }
}

fn answer(call: Uuid, sdp: &str) -> call_request::Frame {
    call_request::Frame::Accept(v1::CallAccept {
        call_id: id_bytes(call),
        answer_sdp: sdp.to_owned(),
    })
}

fn camera(call: Uuid, is_on: bool) -> call_request::Frame {
    let call_id = id_bytes(call);
    call_request::Frame::Camera(CallCamera { call_id, is_on })
}

fn offer_again(call: Uuid, sdp: String) -> call_request::Frame {
    call_request::Frame::Renegotiate(CallRenegotiate {
        call_id: id_bytes(call),
        sdp,
        r#type: CallSdpType::Offer.into(),
    })
}

fn hangup(call: Uuid) -> call_request::Frame {
    call_request::Frame::Hangup(v1::CallHangup {
        call_id: id_bytes(call),
        reason: None,
    })
}

fn is_no_video(status: &Status) -> bool {
    let error = error_from_status(status);
    (error.code(), error.message.as_str()) == (ErrorCode::Invalid, "video is not available")
}

/// The next signal, which carries a camera: the devices it goes to and the state.
async fn next_camera(signals: &mut PubSub) -> (Vec<Vec<u8>>, bool) {
    let (_, to, frame) = next_signal(signals).await;
    let call_signal::Frame::Camera(camera) = frame else {
        panic!("not a camera: {frame:?}");
    };
    (to, camera.is_on)
}

/// Two contacts with a device each, both connected.
struct Two {
    env: Env,
    alice: Party,
    bob: Party,
}

impl Two {
    async fn new() -> Self {
        let mut env = env(Timing::default()).await;
        let (alice, bob) = (env.user().await, env.user().await);
        env.contacts(alice, bob).await;
        for party in [alice, bob] {
            env.online(party.user, party.device).await;
        }
        Self { env, alice, bob }
    }

    async fn send(&self, from: Peer, frame: call_request::Frame) -> Result<CallReply, Status> {
        let request = CallRequest {
            user_id: id_bytes(from.party.user.0),
            device_id: id_bytes(from.party.device.0),
            frame: Some(frame),
            video_active: from.is_able,
        };
        self.env.service.call(request).await
    }

    async fn ring(&self, from: Peer, media: &[i32]) -> Uuid {
        let call = Uuid::now_v7();
        let invite = call_request::Frame::Invite(call_invite(call, self.bob.user, media));
        let reply = self.send(from, invite).await.unwrap();
        assert_eq!(reply.ended, None);
        call
    }

    /// A call of Alice that Bob answered.
    async fn talk(&self, alice: Peer, bob: Peer) -> Uuid {
        let call = self.ring(alice, &[AUDIO]).await;
        self.send(bob, answer(call, ANSWER)).await.unwrap();
        call
    }

    /// The one call that a device finds after it connected again.
    async fn synced(&self, of: Peer) -> v1::CallState {
        let connection = Uuid::now_v7();
        let now = self.env.service.redis().now().await.unwrap();
        let mut admin = self.env.admin.clone();
        let _: () = redis::cmd("ZADD")
            .arg(presence_conns_key(of.party.user.0))
            .arg(now + 90_000)
            .arg(connection.to_string())
            .query_async(&mut admin)
            .await
            .unwrap();
        let mut request = device_request(of.party.user, of.party.device, connection);
        request.video_active = of.is_able;
        let sync = self.env.service.attach(request).await.unwrap();
        let [state] = sync.calls.try_into().expect("one call");
        state
    }

    /// What the newest entry of both histories says.
    async fn kinds(&self, count: usize) -> [MediaKind; 2] {
        let mine = history_with(&self.env, self.alice.user, count).await;
        let theirs = history_with(&self.env, self.bob.user, count).await;
        assert_eq!(mine[0].call_id, theirs[0].call_id);
        [mine[0].media, theirs[0].media]
    }
}

#[tokio::test]
async fn only_a_connection_with_video_starts_a_video_call_and_its_first_offer_is_sound() {
    let two = Two::new().await;
    let (alice, bob) = (two.alice, two.bob);
    let mut signals = two.env.subscribe(&[bob.user]).await;
    let mut invite = call_invite(Uuid::now_v7(), bob.user, &[AUDIO, VIDEO]);

    let frame = call_request::Frame::Invite(invite.clone());
    let status = two.send(sound_only(alice), frame).await.unwrap_err();
    assert!(is_no_video(&status));
    for media in [vec![VIDEO], vec![VIDEO, AUDIO], vec![AUDIO, AUDIO], vec![]] {
        let frame = call_request::Frame::Invite(call_invite(Uuid::now_v7(), bob.user, &media));
        let status = two.send(able(alice), frame).await.unwrap_err();
        assert_eq!(code(&status), ErrorCode::Invalid, "{media:?}");
    }
    invite.offer_sdp = with_video(OFFER);
    let frame = call_request::Frame::Invite(invite);
    let status = two.send(able(alice), frame).await.unwrap_err();
    assert!(is_no_video(&status));
    nothing_more(&mut signals).await;

    let call = two.ring(able(alice), &[AUDIO, VIDEO]).await;
    let status = two
        .send(able(bob), answer(call, &with_video(ANSWER)))
        .await
        .unwrap_err();
    assert!(is_no_video(&status), "the first answer is sound too");
}

/// The next ring as the gateway gets it: started as video, and the caller's device can show it.
async fn next_ring(signals: &mut PubSub) -> (bool, bool) {
    let message = signals.on_message().next().await.unwrap();
    let notification = Notification::decode(message.get_payload_bytes()).unwrap();
    let Some(Kind::Call(signal)) = notification.kind else {
        panic!("not a call signal");
    };
    let Some(call_signal::Frame::Incoming(incoming)) = signal.frame else {
        panic!("not a ring");
    };
    // A gateway from before video hands the frame on as it is.
    assert_eq!((incoming.media, incoming.takes_video), (vec![AUDIO], false));
    (signal.started_as_video, signal.caller_takes_video)
}

#[tokio::test]
async fn a_ring_tells_the_gateway_about_video_beside_the_frame() {
    let two = Two::new().await;
    let mut signals = two.env.subscribe(&[two.bob.user]).await;
    let (sound, video) = ([AUDIO].as_slice(), [AUDIO, VIDEO].as_slice());
    let calls = [
        (able(two.alice), video, (true, true)),
        (able(two.alice), sound, (false, true)),
        (sound_only(two.alice), sound, (false, false)),
    ];
    for (from, media, expected) in calls {
        let call = two.ring(from, media).await;
        assert_eq!(next_ring(&mut signals).await, expected);
        two.send(from, hangup(call)).await.unwrap();
        for _ in ["the end", "the history"] {
            next_signal(&mut signals).await;
        }
    }
}

#[tokio::test]
async fn each_ringing_device_sees_the_call_as_it_can_show_it() {
    let mut two = Two::new().await;
    let (alice, bob) = (two.alice, two.bob);
    let tablet = Party {
        device: DeviceId::new(),
        ..bob
    };
    let registered = two.env.messaging.device_registered(tablet.device, bob.user);
    registered.await.unwrap();
    two.env.online(bob.user, tablet.device).await;
    two.ring(able(alice), &[AUDIO, VIDEO]).await;

    for (viewer, media, takes_video) in [
        (able(bob), vec![AUDIO, VIDEO], true),
        (sound_only(tablet), vec![AUDIO], false),
        (able(alice), vec![AUDIO, VIDEO], false),
    ] {
        let state = two.synced(viewer).await;
        assert_eq!((state.media, state.takes_video), (media, takes_video));
        assert!(!state.peer_camera_on);
    }
}

/// What the caller's device learns with the next answer.
async fn next_answer(signals: &mut PubSub) -> bool {
    let (_, _, frame) = next_signal(signals).await;
    let call_signal::Frame::Accepted(accepted) = frame else {
        panic!("not an answer: {frame:?}");
    };
    accepted.takes_video
}

async fn an_answered_call_takes_video(is_caller_able: bool, is_callee_able: bool) {
    let two = Two::new().await;
    let caller = Peer {
        party: two.alice,
        is_able: is_caller_able,
    };
    let callee = Peer {
        party: two.bob,
        is_able: is_callee_able,
    };
    let expected = is_caller_able && is_callee_able;
    let mut signals = two.env.subscribe(&[two.alice.user]).await;

    let call = two.talk(caller, callee).await;
    assert_eq!(next_answer(&mut signals).await, expected);
    // The answer came twice: its reply was lost.
    two.send(callee, answer(call, ANSWER)).await.unwrap();
    assert_eq!(next_answer(&mut signals).await, expected);

    // Both learn it from CallSync too, in case they were away at the answer.
    for viewer in [caller, callee] {
        let state = two.synced(viewer).await;
        assert_eq!((state.media, state.takes_video), (vec![AUDIO], expected));
    }
}

#[tokio::test]
async fn the_device_that_answers_decides_whether_the_call_takes_video() {
    an_answered_call_takes_video(true, true).await;
    an_answered_call_takes_video(true, false).await;
    an_answered_call_takes_video(false, true).await;
}

#[tokio::test]
async fn a_camera_reaches_the_other_device_and_waits_for_one_that_is_away() {
    let two = Two::new().await;
    let (alice, bob) = (able(two.alice), able(two.bob));
    let call = two.talk(alice, bob).await;
    let mut signals = two.env.subscribe(&[alice.party.user, bob.party.user]).await;

    for is_on in [true, true, false, true] {
        two.send(alice, camera(call, is_on)).await.unwrap();
    }
    for is_on in [true, false, true] {
        let relayed = next_camera(&mut signals).await;
        assert_eq!(relayed, (devices(&[bob.party.device]), is_on));
    }
    nothing_more(&mut signals).await;

    assert!(two.synced(bob).await.peer_camera_on);
    assert!(!two.synced(alice).await.peer_camera_on, "his is off");
    let without = two.synced(sound_only(two.bob)).await;
    assert!(!without.peer_camera_on && !without.takes_video);
}

#[tokio::test]
async fn cameras_and_video_lines_need_a_call_that_takes_video() {
    let two = Two::new().await;
    let (alice, bob) = (able(two.alice), able(two.bob));
    let video = || with_video(OFFER);

    let ringing = two.ring(alice, &[AUDIO, VIDEO]).await;
    let early = two.send(alice, camera(ringing, true)).await.unwrap_err();
    assert_eq!(code(&early), ErrorCode::CallNotFound);
    two.send(alice, hangup(ringing)).await.unwrap();

    let sound = two.talk(alice, sound_only(two.bob)).await;
    for frame in [camera(sound, true), offer_again(sound, video())] {
        let status = two.send(alice, frame).await.unwrap_err();
        assert!(is_no_video(&status));
    }
    let restart = offer_again(sound, OFFER.to_owned());
    two.send(alice, restart).await.unwrap();
    two.send(alice, hangup(sound)).await.unwrap();

    let call = two.talk(alice, bob).await;
    two.send(alice, offer_again(call, video())).await.unwrap();
    let doubled = offer_again(call, with_video(&video()));
    let status = two.send(alice, doubled).await.unwrap_err();
    assert!(is_no_video(&status));
}

#[tokio::test]
async fn both_histories_say_video_when_it_was_one_or_a_camera_was_on() {
    let two = Two::new().await;
    let (alice, bob) = (able(two.alice), able(two.bob));
    let video = [MediaKind::Video; 2];

    let call = two.talk(alice, bob).await;
    two.send(bob, hangup(call)).await.unwrap();
    assert_eq!(two.kinds(1).await, [MediaKind::Audio; 2]);

    let call = two.talk(alice, bob).await;
    for is_on in [true, false] {
        two.send(bob, camera(call, is_on)).await.unwrap();
    }
    two.send(bob, hangup(call)).await.unwrap();
    assert_eq!(two.kinds(2).await, video);

    let call = two.ring(alice, &[AUDIO, VIDEO]).await;
    two.send(alice, hangup(call)).await.unwrap();
    assert_eq!(two.kinds(3).await, video);
}

#[tokio::test]
async fn a_video_call_that_never_rang_is_in_the_history_as_one() {
    let mut two = Two::new().await;
    let carol = two.env.user().await;
    two.env.contacts(two.alice, carol).await;
    two.env.contacts(two.bob, carol).await;
    let invite = |to: Party| {
        let invite = call_invite(Uuid::now_v7(), to.user, &[AUDIO, VIDEO]);
        call_request::Frame::Invite(invite)
    };

    let reply = two.send(able(two.alice), invite(carol)).await.unwrap();
    assert_eq!(reply.ended.unwrap().reason(), CallEndReason::Unreachable);
    let mine = history_with(&two.env, two.alice.user, 1).await;
    assert_eq!(mine[0].media, MediaKind::Video);

    two.env.online(carol.user, carol.device).await;
    two.ring(able(two.alice), &[AUDIO]).await;
    let reply = two.send(able(carol), invite(two.bob)).await.unwrap();
    assert_eq!(reply.ended.unwrap().reason(), CallEndReason::Busy);
    for user in [carol.user, two.bob.user] {
        let busy = history_with(&two.env, user, 1).await;
        assert_eq!(
            (busy[0].outcome, busy[0].media),
            (EndReason::Busy, MediaKind::Video)
        );
    }
}

/// During an update a replica from before video ticks the call, writes the record as it knows it,
/// and drops the rest.
#[tokio::test]
async fn a_running_video_call_survives_a_write_of_an_older_replica() {
    let two = Two::new().await;
    let (alice, bob) = (able(two.alice), able(two.bob));
    let call = two.ring(alice, &[AUDIO, VIDEO]).await;
    two.send(bob, answer(call, ANSWER)).await.unwrap();
    two.send(alice, camera(call, true)).await.unwrap();

    let key = format!("calls:{{calls}}:call:{call}");
    let mut admin = two.env.admin.clone();
    let mut read = redis::cmd("HGET");
    read.arg(&key).arg("rec");
    let record: String = read.query_async(&mut admin).await.unwrap();
    let mut record: serde_json::Value = serde_json::from_str(&record).unwrap();
    record.as_object_mut().unwrap().remove("video").unwrap();
    let mut write = redis::cmd("HSET");
    write.arg(&key).arg("rec").arg(record.to_string());
    let _: () = write.query_async(&mut admin).await.unwrap();

    let state = two.synced(bob).await;
    assert_eq!(state.media, [AUDIO, VIDEO]);
    assert!(state.takes_video && state.peer_camera_on);
    let restart = offer_again(call, with_video(OFFER));
    two.send(bob, restart).await.unwrap();
}
