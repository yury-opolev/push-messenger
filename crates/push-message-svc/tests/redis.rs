//! `RedisNotifier` and `RedisPresence` against a real Redis (Docker must be running).

use std::sync::Arc;
use std::time::Duration;

use prost::Message;
use push_domain::{
    Attachment, AttachmentId, ClientMsgId, ContentType, ConversationId, DeviceId, Entry, EntryKind,
    Event, FileMeta, InMemoryStore, MessageId, Messaging, Notifier, PresenceView,
    RecordingNotifier, SystemClock, UserId,
};
use push_message_svc::{
    HashBlocklist, MessagingApi, PresenceStates, PresenceUnavailable, RedisNotifier,
};
use push_proto::internal::v1::messaging_server::Messaging as MessagingRpc;
use push_proto::internal::v1::{
    AnnouncePresenceRequest, EntriesAvailable, Notification, RequestCall, notification::Kind,
};
use push_proto::v1::{self, GetPresence, PresenceState, request, response};
use push_proto::{id_bytes, notify_channel, presence_conns_key, presence_state_key};
use testcontainers_modules::redis::Redis;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tokio_stream::StreamExt;
use tonic::Request;

async fn redis() -> (ContainerAsync<Redis>, String) {
    let container = Redis::default()
        .with_tag("7-alpine")
        .start()
        .await
        .expect("start a Redis container (is Docker running?)");
    let port = container
        .get_host_port_ipv4(6379)
        .await
        .expect("the Redis port");
    (container, format!("redis://127.0.0.1:{port}"))
}

#[tokio::test]
async fn a_published_event_reaches_the_users_channel() {
    let (_container, url) = redis().await;
    let user = UserId::new();
    let mut subscriber = redis::Client::open(url.as_str())
        .unwrap()
        .get_async_pubsub()
        .await
        .expect("connect a subscriber");
    subscriber
        .subscribe(notify_channel(user.0))
        .await
        .expect("subscribe");

    let notifier = RedisNotifier::connect(&url).await.expect("connect");
    notifier
        .publish(&[Event::EntriesAvailable { users: vec![user] }])
        .await;

    let mut messages = subscriber.on_message();
    let message = tokio::time::timeout(Duration::from_secs(5), messages.next())
        .await
        .expect("a notification within 5 s")
        .expect("the subscription is open");
    assert_eq!(message.get_channel_name(), notify_channel(user.0));
    let notification = Notification::decode(message.get_payload_bytes()).unwrap();
    assert_eq!(
        notification.kind,
        Some(Kind::EntriesAvailable(EntriesAvailable {}))
    );
}

/// The event after a scan of an image with this digest and a preview.
fn scanned_image(to: UserId, sha256: u8) -> Event {
    let now = chrono::Utc::now();
    let image = Attachment {
        id: AttachmentId::new(),
        uploader: to,
        conversation: None,
        message: None,
        ordinal: 0,
        media_type: "image/png".into(),
        size: 3,
        width: 1,
        height: 1,
        sha256: vec![sha256; 32],
        thumbnail: vec![9],
        created_at: now,
        claimed_at: None,
        file: FileMeta::default(),
    };
    Event::EntryUpdated {
        to: vec![to],
        entry: Box::new(Entry {
            conversation_id: ConversationId::new(),
            seq: 1,
            message_id: MessageId::new(),
            client_msg_id: ClientMsgId::new(),
            kind: EntryKind::Message,
            target_seq: None,
            sender_id: to,
            sender_device_id: None,
            content_type: ContentType::Text,
            body: None,
            client_ts: None,
            server_ts: now,
            edited_at: None,
            edit_seq: None,
            deleted_at: None,
            answer_seq: None,
            approvals_off: None,
        }),
        attachments: vec![image],
        reactions: Vec::new(),
    }
}

#[tokio::test]
async fn the_event_after_a_scan_follows_the_blocklist_of_the_service() {
    let (_container, url) = redis().await;
    let user = UserId::new();
    let client = redis::Client::open(url.as_str()).unwrap();
    let mut subscriber = client.get_async_pubsub().await.unwrap();
    subscriber.subscribe(notify_channel(user.0)).await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sha256.txt");
    std::fs::write(&path, "07".repeat(32)).unwrap();
    let blocklist = Arc::new(HashBlocklist::load(path).unwrap());
    let notifier = RedisNotifier::connect(&url).await.unwrap();
    let notifier = notifier.with_blocklist(Some(blocklist));

    let events = [scanned_image(user, 7), scanned_image(user, 1)];
    notifier.publish(&events).await;

    let mut messages = subscriber.on_message();
    for expected in [Vec::new(), vec![9]] {
        let message = tokio::time::timeout(Duration::from_secs(5), messages.next());
        let message = message.await.unwrap().unwrap();
        let sent = Notification::decode(message.get_payload_bytes()).unwrap();
        let Some(Kind::EntryUpdated(deliver)) = sent.kind else {
            panic!("not an entry update");
        };
        assert_eq!(deliver.attachments[0].thumbnail, expected);
    }
}

#[tokio::test]
async fn publishing_without_redis_returns_without_failing() {
    let (container, url) = redis().await;
    let notifier = RedisNotifier::connect(&url).await.expect("connect");
    container.stop().await.expect("stop Redis");
    let events = [Event::EntriesAvailable {
        users: vec![UserId::new()],
    }];
    tokio::time::timeout(Duration::from_secs(30), notifier.publish(&events))
        .await
        .expect("a failed publish gives up instead of hanging");
}

#[tokio::test]
async fn the_publish_after_redis_closed_the_connection_still_rings() {
    let (_container, url) = redis().await;
    let user = UserId::new();
    let client = redis::Client::open(url.as_str()).unwrap();
    let mut subscriber = client
        .get_async_pubsub()
        .await
        .expect("connect a subscriber");
    subscriber
        .subscribe(notify_channel(user.0))
        .await
        .expect("subscribe");
    let mut admin = client.get_multiplexed_async_connection().await.unwrap();
    let notifier = RedisNotifier::connect(&url).await.expect("connect");
    let events = [Event::EntriesAvailable { users: vec![user] }];
    notifier.publish(&events).await;
    let mut messages = subscriber.on_message();
    for pause in [None, Some(Duration::ZERO), Some(Duration::from_millis(200))] {
        if let Some(pause) = pause {
            // The subscriber is a pub/sub client: only the notifier's connection closes.
            let killed: i64 = redis::cmd("CLIENT")
                .arg("KILL")
                .arg("TYPE")
                .arg("normal")
                .arg("SKIPME")
                .arg("yes")
                .query_async(&mut admin)
                .await
                .unwrap();
            assert_eq!(killed, 1);
            tokio::time::sleep(pause).await;
            notifier.publish(&events).await;
        }
        let message = tokio::time::timeout(Duration::from_secs(5), messages.next())
            .await
            .unwrap_or_else(|_| panic!("a notification within 5 s ({pause:?})"))
            .expect("the subscription is open");
        assert_eq!(message.get_channel_name(), notify_channel(user.0));
    }
}

#[tokio::test]
async fn the_read_script_reports_online_offline_and_flips_once() {
    let (_container, url) = redis().await;
    let mut admin = redis::Client::open(url.as_str())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let (online, gone, never) = (UserId::new(), UserId::new(), UserId::new());
    let now_ms = chrono::Utc::now().timestamp_millis();
    let minute = 1_760_000_040_i64;
    let _: () = redis::cmd("ZADD")
        .arg(presence_conns_key(online.0))
        .arg(now_ms + 60_000)
        .arg("connection-1")
        .query_async(&mut admin)
        .await
        .unwrap();
    let _: () = redis::cmd("ZADD")
        .arg(presence_conns_key(gone.0))
        .arg(now_ms - 60_000)
        .arg("connection-2")
        .query_async(&mut admin)
        .await
        .unwrap();
    let _: () = redis::cmd("HSET")
        .arg(presence_state_key(gone.0))
        .arg("on")
        .arg("1")
        .arg("seen")
        .arg(minute)
        .query_async(&mut admin)
        .await
        .unwrap();

    let presence = RedisNotifier::connect(&url)
        .await
        .expect("connect")
        .presence();
    let users = [online, gone, never];
    let last_seen = chrono::DateTime::from_timestamp(minute, 0);
    let read = presence.states(&users).await.unwrap();
    assert!(!read.in_doubt);
    assert_eq!(
        read.views,
        [
            PresenceView::Online,
            PresenceView::Offline { last_seen },
            PresenceView::Offline { last_seen: None },
        ]
    );
    assert_eq!(read.flipped, [gone]);

    let read = presence.states(&users).await.unwrap();
    assert_eq!(read.views[1], PresenceView::Offline { last_seen });
    assert!(read.flipped.is_empty(), "a user flips only once");
    let expired: i64 = redis::cmd("ZCARD")
        .arg(presence_conns_key(gone.0))
        .query_async(&mut admin)
        .await
        .unwrap();
    assert_eq!(expired, 0, "the expired lease is pruned");

    // A Redis that lost its scripts (a restart or SCRIPT FLUSH) is loaded again.
    let _: () = redis::cmd("SCRIPT")
        .arg("FLUSH")
        .query_async(&mut admin)
        .await
        .unwrap();
    let read = presence.states(&[online]).await.unwrap();
    assert_eq!(read.views, [PresenceView::Online]);
    assert!(!read.in_doubt, "a script Redis lost never ran: no doubt");
}

#[tokio::test]
async fn presence_reads_without_redis_answer_offline_and_push_nothing() {
    let (container, url) = redis().await;
    let presence = RedisNotifier::connect(&url)
        .await
        .expect("connect")
        .presence();
    let notifier = Arc::new(RecordingNotifier::default());
    let messaging = Arc::new(Messaging::new(
        InMemoryStore::default(),
        SystemClock,
        Arc::clone(&notifier),
    ));
    let (alice, bob) = (UserId::new(), UserId::new());
    for user in [alice, bob] {
        messaging
            .device_registered(DeviceId::new(), user)
            .await
            .unwrap();
    }
    messaging.contact_request(alice, bob).await.unwrap();
    messaging.contact_accept(bob, alice).await.unwrap();
    let api = MessagingApi::with_presence(Arc::clone(&messaging), Arc::new(presence.clone()));
    container.stop().await.expect("stop Redis");
    notifier.take();

    let users = [UserId::new(), UserId::new()];
    let failed = tokio::time::timeout(Duration::from_secs(30), presence.states(&users))
        .await
        .expect("a failed read gives up instead of hanging");
    assert!(matches!(failed, Err(PresenceUnavailable { .. })));

    let get = request::Body::GetPresence(GetPresence {
        user_ids: vec![id_bytes(bob.0), id_bytes(alice.0)],
    });
    let call = RequestCall {
        user_id: id_bytes(alice.0),
        request: Some(v1::Request {
            request_id: 7,
            body: Some(get),
        }),
        ..Default::default()
    };
    let answered = tokio::time::timeout(Duration::from_secs(30), api.request(Request::new(call)))
        .await
        .expect("GetPresence gives up instead of hanging")
        .expect("GetPresence answers")
        .into_inner();
    let Some(response::Body::Presences(list)) = answered.body else {
        panic!("not a presence list");
    };
    assert_eq!(
        list.presences
            .iter()
            .map(|presence| (presence.state(), presence.last_seen))
            .collect::<Vec<_>>(),
        [(PresenceState::Offline, None); 2]
    );

    let announce = AnnouncePresenceRequest {
        user_id: id_bytes(alice.0),
    };
    tokio::time::timeout(
        Duration::from_secs(30),
        api.announce_presence(Request::new(announce)),
    )
    .await
    .expect("an announcement gives up instead of hanging")
    .expect("an announcement that read nothing still succeeds");
    assert_eq!(notifier.take(), vec![], "nothing is pushed");
}
