//! A push says whether a call is a video call, and its size does not.

use push_proto::v1::CallMedia;

use super::env::{ALL, Env, cancel, ring_with};

#[tokio::test]
async fn a_video_call_says_so_to_the_device_but_not_to_the_push_service() {
    let env = Env::new().await;
    let (alice, bob) = env.friends().await;
    let sound = [CallMedia::Audio].as_slice();
    let video = [CallMedia::Audio, CallMedia::Video].as_slice();
    let mut said = Vec::new();
    // A browser of the tests reads one message, so each one goes to a new subscription.
    for (round, media) in [(0, sound), (1, video)] {
        let rings = env.subscribe(bob, &format!("ring-{round}"), ALL).await;
        let call = ring_with(&env.service, alice, bob, media).await;
        env.requests(2 * round + 1).await;
        let ends = env.subscribe(bob, &format!("end-{round}"), ALL).await;
        cancel(&env.service, alice, call).await;
        let requests = env.requests(2 * round + 2).await;
        for one in [rings, ends] {
            said.push(one.read(&requests).get("video").cloned());
        }
    }

    assert_eq!(said, [None, None, Some(true.into()), Some(true.into())]);
    let sizes = env.requests(4).await.into_iter().map(|one| one.body.len());
    let sizes: Vec<usize> = sizes.collect();
    assert_eq!(sizes, [sizes[0]; 4]);
}
