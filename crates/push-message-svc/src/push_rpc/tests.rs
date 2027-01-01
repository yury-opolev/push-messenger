use chrono::{TimeDelta, Utc};
use push_domain::{DomainError, InMemoryStore, ManualClock, PushKind, Store, Tx};
use push_proto::internal::v1::push_subscriptions_server::PushSubscriptions as _;
use push_proto::{error_from_status, id_bytes};
use tonic::Code;

use super::*;
use crate::web_push::endpoint::PushService;

const PUBLIC_KEY: &str = "the-public-key-of-this-server";
const ENDPOINT: &str = "https://fcm.googleapis.com/fcm/send/secret-part";
const SWITCHES: PushSwitches = PushSwitches {
    calls: true,
    missed_calls: false,
    messages: false,
    session_questions: Some(false),
    session_finished: Some(true),
    session_messages: Some(false),
};

struct World {
    store: InMemoryStore,
    api: PushSubscriptionsApi<InMemoryStore, ManualClock>,
}

fn world_with(settings: Option<WebPushSettings>) -> World {
    let store = InMemoryStore::new();
    let clock = ManualClock::new(Utc::now());
    World {
        api: PushSubscriptionsApi::new(store.clone(), clock, settings),
        store,
    }
}

fn world() -> World {
    world_with(Some(WebPushSettings {
        public_key: PUBLIC_KEY.to_owned(),
        services: Services::new([PushService::Google]),
    }))
}

impl World {
    async fn device(&self) -> PushDevice {
        let (user, device) = (UserId::new(), DeviceId::new());
        let mut tx = self.store.begin().await.unwrap();
        tx.insert_user(user).await.unwrap();
        tx.insert_device(device, user).await.unwrap();
        tx.commit().await.unwrap();
        PushDevice {
            user_id: id_bytes(user.0),
            device_id: id_bytes(device.0),
        }
    }

    async fn put(&self, request: PutPushSubscriptionRequest) -> Result<Vec<u8>, Status> {
        let reply = self.api.put(Request::new(request)).await?;
        Ok(reply.into_inner().who_key)
    }

    async fn switches(&self, device: &PushDevice) -> Option<PushSwitches> {
        let reply = self.api.get(Request::new(device.clone())).await.unwrap();
        let state = reply.into_inner();
        assert_eq!(state.public_key, PUBLIC_KEY);
        assert!(state.has_session_switches);
        state.switches
    }

    /// The endpoints that a call to the user of `device` reaches.
    async fn reached(&self, device: &PushDevice) -> Vec<String> {
        let user = parse_id(&device.user_id, "user_id", UserId).unwrap();
        let found = self
            .store
            .push_subscriptions_for(user, PushKind::Call, self.api.clock.now())
            .await
            .unwrap();
        found.into_iter().map(|one| one.target.endpoint).collect()
    }
}

/// The base point of P-256, which is a valid public key.
fn point() -> Vec<u8> {
    let digits = "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296\
                  4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5";
    (0..digits.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).unwrap())
        .collect()
}

fn request(device: &PushDevice) -> PutPushSubscriptionRequest {
    PutPushSubscriptionRequest {
        device: Some(device.clone()),
        endpoint: ENDPOINT.to_owned(),
        p256dh: point(),
        auth: vec![9; 16],
        switches: Some(SWITCHES),
    }
}

#[tokio::test]
async fn a_device_subscribes_reads_its_switches_and_unsubscribes() {
    let world = world();
    let device = world.device().await;
    assert_eq!(world.switches(&device).await, None);

    let key = world.put(request(&device)).await.unwrap();

    assert_eq!(key.len(), 32);
    assert_eq!(world.switches(&device).await, Some(SWITCHES));
    assert_eq!(world.reached(&device).await, [ENDPOINT]);
    for _ in 0..2 {
        world
            .api
            .delete(Request::new(device.clone()))
            .await
            .unwrap();
        assert_eq!(world.switches(&device).await, None);
    }
}

/// Each switch turns on its own kind and no other, in the store and in the answer.
#[tokio::test]
async fn no_switch_is_taken_for_another() {
    let world = world();
    let device = world.device().await;
    let user = parse_id(&device.user_id, "user_id", UserId).unwrap();
    let kinds = [
        PushKind::Call,
        PushKind::MissedCall,
        PushKind::Message,
        PushKind::SessionQuestion,
        PushKind::SessionFinished,
        PushKind::SessionMessage,
    ];
    for (index, wanted) in kinds.into_iter().enumerate() {
        let switches = PushSwitches {
            calls: index == 0,
            missed_calls: index == 1,
            messages: index == 2,
            session_questions: Some(index == 3),
            session_finished: Some(index == 4),
            session_messages: Some(index == 5),
        };
        let mut only_one = request(&device);
        only_one.switches = Some(switches);
        world.put(only_one).await.unwrap();

        assert_eq!(world.switches(&device).await, Some(switches));
        for kind in kinds {
            let now = world.api.clock.now();
            let found = world.store.push_subscriptions_for(user, kind, now).await;
            assert_eq!(
                found.unwrap().len(),
                usize::from(kind == wanted),
                "{kind:?}"
            );
        }
    }
}

/// Sends `switches` without a choice about sessions, as an older auth-svc or web app does.
#[tokio::test]
async fn without_choices_the_answer_says_what_counts() {
    let world = world();
    let device = world.device().await;
    for messages in [true, false] {
        let old = PushSwitches {
            calls: true,
            messages,
            ..PushSwitches::default()
        };
        let mut from_an_old_app = request(&device);
        from_an_old_app.switches = Some(old);
        world.put(from_an_old_app).await.unwrap();

        let expected = PushSwitches {
            session_questions: Some(messages),
            session_finished: Some(messages),
            session_messages: Some(false),
            ..old
        };
        assert_eq!(world.switches(&device).await, Some(expected));
    }
}

#[tokio::test]
async fn a_renewal_answers_the_same_key_and_another_device_gets_another() {
    let world = world();
    let (device, other) = (world.device().await, world.device().await);

    let first = world.put(request(&device)).await.unwrap();
    let renewed = world.put(request(&device)).await.unwrap();
    let mut second_browser = request(&other);
    second_browser.endpoint.push('2');
    let second = world.put(second_browser).await.unwrap();

    assert_eq!(first, renewed);
    assert_ne!(first, second);
}

#[tokio::test]
async fn every_spelling_of_an_address_is_the_same_browser() {
    let world = world();
    let former = world.device().await;
    world.put(request(&former)).await.unwrap();

    for spelling in [
        "HTTPS://FCM.googleapis.com/fcm/send/secret-part",
        "https://fcm.googleapis.com:443/fcm/send/secret-part",
        "https://fcm.googleapis.com/fcm/./x/../send/secret-part",
    ] {
        let newest = world.device().await;
        let mut moved = request(&newest);
        moved.endpoint = spelling.to_owned();
        world.put(moved).await.unwrap();

        assert_eq!(world.reached(&newest).await, [ENDPOINT], "{spelling}");
        assert!(world.reached(&former).await.is_empty());
        world.put(request(&former)).await.unwrap();
        assert!(world.reached(&newest).await.is_empty(), "{spelling}");
    }
}

#[tokio::test]
async fn a_subscription_that_could_not_be_used_is_refused_and_not_stored() {
    let world = world();
    let device = world.device().await;
    let mut off_the_curve = point();
    off_the_curve[64] ^= 1;
    let good = request(&device);
    let cases = [
        (
            "endpoint",
            "https://push.evil.example/secret-part",
            point(),
            vec![9; 16],
        ),
        (
            "endpoint",
            "http://fcm.googleapis.com/secret-part",
            point(),
            vec![9; 16],
        ),
        ("p256dh", ENDPOINT, off_the_curve, vec![9; 16]),
        ("p256dh", ENDPOINT, vec![4; 64], vec![9; 16]),
        ("auth", ENDPOINT, point(), vec![9; 15]),
        ("auth", ENDPOINT, point(), vec![9; 17]),
    ];
    for (field, endpoint, p256dh, auth) in cases {
        let bad = PutPushSubscriptionRequest {
            endpoint: endpoint.to_owned(),
            p256dh,
            auth,
            ..good.clone()
        };
        let refused = world.put(bad).await.unwrap_err();

        assert_eq!(refused.code(), Code::InvalidArgument, "{field}");
        let message = error_from_status(&refused).message;
        assert!(message.starts_with(&format!("{field}: ")), "{message}");
        assert!(!format!("{refused:?}").contains("secret-part"));
        assert!(world.reached(&device).await.is_empty(), "{field}");
    }
}

#[tokio::test]
async fn an_unknown_device_may_try_again_and_a_revoked_or_foreign_one_may_not() {
    let world = world();
    let (device, stranger) = (world.device().await, world.device().await);
    let unknown = PushDevice {
        device_id: id_bytes(DeviceId::new().0),
        ..device.clone()
    };
    let foreign = PushDevice {
        user_id: stranger.user_id.clone(),
        ..device.clone()
    };

    let refused = world.put(request(&unknown)).await.unwrap_err();
    assert_eq!(refused.code(), Code::Unavailable);
    let refused = world.put(request(&foreign)).await.unwrap_err();
    assert_eq!(refused.code(), Code::PermissionDenied);

    world.put(request(&device)).await.unwrap();
    let id = parse_id(&device.device_id, "device_id", DeviceId).unwrap();
    let mut tx = world.store.begin().await.unwrap();
    tx.revoke_device(id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(world.switches(&device).await, None);
    let refused = world.put(request(&device)).await.unwrap_err();
    assert_eq!(refused.code(), Code::PermissionDenied);
}

#[tokio::test]
async fn a_subscription_ends_30_days_after_its_last_renewal() {
    let world = world();
    let device = world.device().await;
    world.put(request(&device)).await.unwrap();

    world.api.clock.advance(TimeDelta::days(30));

    assert_eq!(world.switches(&device).await, None);
}

#[tokio::test]
async fn every_call_is_unimplemented_while_the_feature_is_off() {
    let world = world_with(None);
    let device = world.device().await;

    let got = world.api.get(Request::new(device.clone())).await;
    let put = world.put(request(&device)).await;
    let deleted = world.api.delete(Request::new(device)).await;

    assert_eq!(got.unwrap_err().code(), Code::Unimplemented);
    assert_eq!(put.unwrap_err().code(), Code::Unimplemented);
    assert_eq!(deleted.unwrap_err().code(), Code::Unimplemented);
}

#[tokio::test]
async fn malformed_ids_are_invalid() {
    let world = world();
    let device = world.device().await;
    let mut without_device = request(&device);
    without_device.device = None;
    let refused = world.put(without_device).await.unwrap_err();
    assert_eq!(refused.code(), Code::InvalidArgument);

    let refused = world.api.get(Request::new(PushDevice::default())).await;
    assert_eq!(refused.unwrap_err().code(), Code::InvalidArgument);
}

#[test]
fn a_device_not_relayed_yet_is_retryable() {
    let status = domain_error(DomainError::DeviceNotKnownYet);
    assert!(error_from_status(&status).retryable);
}
