//! Video across two gateways: each connection sees of a call what its client can show.

use push_proto::v1::CallCamera;

use super::*;

const AUDIO: i32 = CallMedia::Audio as i32;
const VIDEO: i32 = CallMedia::Video as i32;

/// Connects as a client that can show video in calls.
async fn video_sync(stack: &Stack, gateway: usize, user: Uuid, device: Uuid) -> (Socket, CallSync) {
    let both = [Capability::Calls, Capability::VideoCalls].map(i32::from);
    sync_with(stack, gateway, (user, device), &both).await
}

fn camera(call: &[u8], is_on: bool) -> CallCamera {
    let call_id = call.to_vec();
    CallCamera { call_id, is_on }
}

async fn expect_ring(socket: &mut Socket, media: &[i32], takes_video: bool) {
    let Body::CallIncoming(incoming) = next_call(socket).await else {
        panic!("expected CallIncoming");
    };
    assert_eq!(incoming.media, media);
    assert_eq!(incoming.takes_video, takes_video);
}

#[tokio::test]
async fn a_video_call_is_a_call_with_sound_for_the_devices_that_show_no_video() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, phone) = person(&stack).await;
    let laptop = device(&stack, bob).await;
    contacts(&stack, alice, bob).await;
    let (mut hers, _) = video_sync(&stack, A, alice, alice_device).await;
    let (mut on_phone, _) = video_sync(&stack, B, bob, phone).await;
    let mut on_laptop = calls_ready(&stack, A, bob, laptop).await;
    wait_online(&stack, bob, 2).await;

    let refused = id_bytes(Uuid::now_v7());
    let media = vec![CallMedia::Audio, CallMedia::Video];
    let frame = invite_frame(&refused, alice, OFFER, media.clone());
    send(&mut on_laptop, frame).await;
    let error = expect_error(&mut on_laptop, &refused, ErrorCode::Invalid).await;
    assert_eq!(error.message, "video is not available");

    let call = id_bytes(Uuid::now_v7());
    send(&mut hers, invite_frame(&call, bob, OFFER, media)).await;
    expect_ring(&mut on_phone, &[AUDIO, VIDEO], true).await;
    expect_ring(&mut on_laptop, &[AUDIO], false).await;
    send(&mut on_phone, accept(&call)).await;
    expect_taken(&mut on_laptop, &call).await;
    let Body::CallAccepted(accepted) = next_call(&mut hers).await else {
        panic!("expected CallAccepted");
    };
    assert!(accepted.takes_video);

    send(&mut on_phone, Body::CallCamera(camera(&call, true))).await;
    let relayed = Body::PeerCallCamera(camera(&call, true));
    assert_eq!(next_call(&mut hers).await, relayed);
    quiet(&mut on_laptop).await;

    // She was away and comes back: once with the same app, once with an older one.
    drop(hers);
    let (_again, sync) = video_sync(&stack, B, alice, alice_device).await;
    let state = &sync.calls[0];
    assert_eq!(state.media, [AUDIO, VIDEO]);
    assert!(state.takes_video && state.peer_camera_on);
    let (mut older, sync) = calls_sync(&stack, A, alice, alice_device).await;
    let state = &sync.calls[0];
    assert_eq!(state.media, [AUDIO]);
    assert!(!state.takes_video && !state.peer_camera_on);
    send(&mut on_phone, Body::CallCamera(camera(&call, false))).await;
    quiet(&mut older).await;
}

#[tokio::test]
async fn an_audio_call_also_says_whether_video_is_possible() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    contacts(&stack, alice, bob).await;
    let (mut his, _) = video_sync(&stack, B, bob, bob_device).await;
    wait_online(&stack, bob, 1).await;

    for is_able in [true, false] {
        let (mut hers, _) = if is_able {
            video_sync(&stack, A, alice, alice_device).await
        } else {
            calls_sync(&stack, A, alice, alice_device).await
        };
        let call = invite(&mut hers, bob).await;
        expect_ring(&mut his, &[AUDIO], is_able).await;
        send(&mut hers, hangup(&call)).await;
        expect_ended(&mut his, &call, CallEndReason::Cancelled).await;
    }
}
