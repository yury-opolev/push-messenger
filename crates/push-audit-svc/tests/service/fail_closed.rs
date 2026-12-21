//! `onSinkFailure: failClosed` end to end: message-svc's Messaging API on PostgreSQL as the
//! runtime role refuses a send in a recorded conversation until push-audit's heartbeat holds.

use std::sync::Arc;

use push_audit::{AuditConfig, EventFamily, SinkFailure};
use push_audit_svc::archive::staging;
use push_audit_svc::{Trail, drain_until};
use push_domain::audit::AuditSettings;
use push_domain::{DeviceId, Messaging, NoopNotifier, SystemClock, UserId};
use push_message_svc::MessagingApi;
use push_proto::internal::v1::SendRequest;
use push_proto::internal::v1::messaging_server::Messaging as MessagingRpc;
use push_proto::v1::{ContentType, ErrorCode, Send};
use push_proto::{error_from_status, id_bytes};
use push_store::{Connector, PgStore};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::common::memory;
use crate::world::World;

type Api = MessagingApi<PgStore, SystemClock, NoopNotifier>;

fn fail_closed() -> AuditConfig {
    let mut config = AuditConfig {
        enabled: true,
        include: vec![EventFamily::Messages],
        on_sink_failure: SinkFailure::FailClosed,
        ..AuditConfig::default()
    };
    config.retention.days = Some(30);
    config
}

/// message-svc's API as its runtime role, with a recorded direct chat of a person.
async fn chat(world: &World) -> (Api, UserId, DeviceId, Vec<u8>) {
    let store = PgStore::new(PgPool::connect_lazy(&world.runtime_url).unwrap());
    let settings = AuditSettings::new(fail_closed());
    let messaging = Messaging::new(store, SystemClock, NoopNotifier).with_audit(settings);
    let (alice, bob, device) = (UserId::new(), UserId::new(), DeviceId::new());
    messaging.device_registered(device, alice).await.unwrap();
    messaging.register_user(bob).await.unwrap();
    messaging.contact_request(alice, bob).await.unwrap();
    messaging.contact_accept(bob, alice).await.unwrap();
    let chat = messaging.open_direct(alice, bob).await.unwrap();
    let api = MessagingApi::new(Arc::new(messaging));
    (api, alice, device, id_bytes(chat.0))
}

async fn send(api: &Api, sender: UserId, device: DeviceId, chat: &[u8]) -> Option<ErrorCode> {
    let request = SendRequest {
        user_id: id_bytes(sender.0),
        device_id: id_bytes(device.0),
        send: Some(Send {
            client_msg_id: id_bytes(Uuid::now_v7()),
            conversation_id: chat.to_vec(),
            content_type: ContentType::Text.into(),
            body: b"hello".to_vec(),
            client_ts: None,
            attachments: Vec::new(),
        }),
    };
    let sent = api.send(tonic::Request::new(request)).await;
    sent.err().map(|status| error_from_status(&status).code())
}

#[tokio::test]
async fn a_send_is_refused_until_push_audit_beats_and_then_its_record_is_drained() {
    let world = World::new().await;
    let (api, alice, device, chat) = chat(&world).await;

    let refused = send(&api, alice, device, &chat).await;
    let memory = memory();
    let connector = Connector::from_options(world.drain_options());
    let trail = Trail::of(&fail_closed());
    let shutdown = CancellationToken::new();
    let settings = push_audit_svc::Settings {
        interval: std::time::Duration::from_millis(50),
        ..push_audit_svc::Settings::default()
    };
    let draining = drain_until(&connector, &memory.stores, &trail, settings, &shutdown);
    let sending = async {
        let mut accepted = Some(ErrorCode::AuditUnavailable);
        for _ in 0..200 {
            accepted = send(&api, alice, device, &chat).await;
            if accepted.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        world.drained().await;
        shutdown.cancel();
        accepted
    };
    let ((), accepted) = tokio::join!(draining, sending);

    assert_eq!(refused, Some(ErrorCode::AuditUnavailable));
    assert_eq!(accepted, None, "the heartbeat lets sends through");
    let today = push_audit::record::Timestamp(chrono::Utc::now()).day();
    let segment = push_audit::Segment {
        day: today,
        shard: 0,
    };
    let parts = staging::read(&memory.stores, segment).await.unwrap();
    let lines: Vec<&String> = parts.iter().flat_map(|part| part.lines.iter()).collect();
    let count = |kind: &str| {
        let field = format!("\"kind\":\"{kind}\"");
        lines.iter().filter(|line| line.contains(&field)).count()
    };
    assert_eq!(
        count("message.sent"),
        1,
        "only the accepted send is recorded"
    );
    assert_eq!(count("audit.config"), 1);
}
