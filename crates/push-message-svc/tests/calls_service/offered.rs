//! What message-svc offers with and without the call engine.

use push_proto::internal::v1::IdentifyRequest;
use push_proto::internal::v1::messaging_server::Messaging as _;

use super::*;

#[tokio::test]
async fn identify_offers_calls_only_with_the_engine() {
    let env = env(Timing::default()).await;
    let alice = env.user().await;
    let identify = || {
        Request::new(IdentifyRequest {
            user_id: id_bytes(alice.user.0),
            device_id: id_bytes(alice.device.0),
            issued_at: chrono::Utc::now().timestamp(),
        })
    };
    let plain = MessagingApi::new(Arc::clone(&env.messaging));
    let answer = plain.identify(identify()).await.unwrap().into_inner();
    assert_eq!(answer.capabilities, [6, 7, 9, 10], "no calls");
    let request = CallRequest {
        user_id: id_bytes(alice.user.0),
        device_id: id_bytes(alice.device.0),
        frame: None,
        video_active: false,
    };
    let status = plain.call(Request::new(request.clone())).await.unwrap_err();
    assert_eq!(
        (status.code(), code(&status)),
        (Code::FailedPrecondition, ErrorCode::NotAvailable)
    );

    let calls: Arc<dyn CallsApi> = env.service.clone();
    let api = MessagingApi::new(Arc::clone(&env.messaging)).with_calls(calls);
    let answer = api.identify(identify()).await.unwrap().into_inner();
    assert_eq!(
        answer.capabilities,
        [6, 7, 9, 10, 1, 8],
        "calls and video too"
    );
    let status = api.call(Request::new(request)).await.unwrap_err();
    assert_eq!(code(&status), ErrorCode::Invalid, "a frame is required");
    let sync = api
        .call_attach(Request::new(device_request(
            alice.user,
            alice.device,
            Uuid::new_v4(),
        )))
        .await
        .unwrap()
        .into_inner();
    assert!(sync.calls.is_empty());
}
