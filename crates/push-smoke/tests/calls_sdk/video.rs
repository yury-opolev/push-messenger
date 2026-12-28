//! An app of push-sdk, such as an agent, that is called from a device with video.

use futures_util::StreamExt;
use push_load::config::Target;
use push_load::http::AuthApi;
use push_load::socket::{Opened, Socket, close, open, send};
use push_proto::v1::frame::Body;
use push_proto::v1::{CallHangup, CallInvite, CallMedia, Capability};
use push_proto::{decode_frame, id_bytes};
use tokio_tungstenite::tungstenite::Message;

use super::*;

/// The device of `app` as another client that shows video. The app must be disconnected.
async fn with_video(stack: &Stack, app: &App, credentials: &Credentials) -> Socket {
    let authority = stack.public_url.trim_start_matches("http://");
    let target = Target::new(&stack.public_url, authority, None).unwrap();
    let api = AuthApi::new(&target).unwrap();
    let signed_in = api.login_account_device(credentials, app.device.0);
    let token = signed_in.await.unwrap().access_token;
    let both = [Capability::Calls, Capability::VideoCalls];
    let Opened::Ready(socket, ready) = open(&target, &token, &both).await.unwrap() else {
        panic!("the gateway takes the device");
    };
    assert!(ready.calls);
    *socket
}

/// The first frame that `wanted` takes.
async fn next<T>(socket: &mut Socket, wanted: impl Fn(Body) -> Option<T>) -> T {
    let search = async {
        loop {
            let message = socket.next().await.expect("the socket is open").unwrap();
            if let Message::Binary(bytes) = message
                && let Some(found) = wanted(decode_frame(&bytes).unwrap())
            {
                return found;
            }
        }
    };
    let found = tokio::time::timeout(WAIT, search).await;
    found.expect("the frame arrives")
}

#[tokio::test]
async fn an_sdk_app_answers_a_video_call_with_sound() {
    let (stack, _containers) = start(&stun_only()).await;
    let dir = data_dir("video");
    let credentials = accounts(&stack, 2).await;
    let mut alice = App::start(&stack, &dir, "alice", &credentials[0], false).await;
    let mut agent = App::start(&stack, &dir, "agent", &credentials[1], true).await;
    befriend(&mut alice, &mut agent).await;
    alice.client.disconnect().unwrap();
    let mut caller = with_video(&stack, &alice, &credentials[0]).await;

    let call = CallId::new();
    let invite = CallInvite {
        call_id: id_bytes(call.0),
        callee_user_id: id_bytes(agent.user.0),
        offer_sdp: OFFER.to_owned(),
        media: [CallMedia::Audio, CallMedia::Video].map(i32::from).to_vec(),
    };
    let ringing_at = now_ms();
    send(&mut caller, Body::CallInvite(invite)).await.unwrap();
    let rung = incoming(&mut [&mut agent], call).await;
    assert_incoming(&rung[0], call, alice.user, ringing_at);
    agent.client.calls().accept(call, ANSWER).await.unwrap();
    let accepted = next(&mut caller, |frame| match frame {
        Body::CallAccepted(accepted) => Some(accepted),
        _ => None,
    });
    let accepted = accepted.await;
    assert_eq!(accepted.answer_sdp, ANSWER);
    assert!(!accepted.takes_video, "the app has no video");

    let hangup = CallHangup {
        call_id: id_bytes(call.0),
        reason: None,
    };
    send(&mut caller, Body::CallHangup(hangup)).await.unwrap();
    assert_eq!(agent.ended(call).await.0, CallEndReason::Completed);

    close(caller).await;
    alice.close().await;
    agent.close().await;
    stack.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
