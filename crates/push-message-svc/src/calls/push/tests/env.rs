//! Calls on a real Redis (Docker must be running), with a push service on this machine.

use std::sync::Arc;
use std::time::Duration;

use push_domain::calls::{CallRecord, Timing};
use push_domain::{
    DeviceId, InMemoryStore, Messaging, PushKinds, PushSubscription, PushSubscriptionStore,
    PushTarget, RecordingNotifier, SystemClock, UserId, WhoKey,
};
use push_proto::internal::v1::{CallDeviceRequest, CallReply, CallRequest, call_request};
use push_proto::v1::{self, CallMedia};
use push_proto::{id_bytes, presence_conns_key};
use serde_json::Value;
use tonic::Status;
use uuid::Uuid;

use super::super::CallPush;
use super::database::Database;
use super::gate::Gate;
use crate::calls::{CallService, CallsApi, RedisCalls};
use crate::metrics::Metrics;
use crate::notify::RedisNotifier;
use crate::web_push::endpoint::{PushService, Services};
use crate::web_push::send::PushClient;
use crate::web_push::testing::browser::{AUTH_SECRET, Browser};
use crate::web_push::testing::server::{HOST, PushServer, Received, Reply};

const OFFER: &str =
    "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
pub(super) const CREATED: Reply = Reply::Head("HTTP/1.1 201 Created");
pub(super) const GONE: Reply = Reply::Head("HTTP/1.1 410 Gone");
/// The switches of a device that wants everything about calls.
pub(super) const ALL: PushKinds = PushKinds {
    calls: true,
    missed_calls: true,
    messages: false,
};

pub(super) type Service = CallService<InMemoryStore, SystemClock, Arc<RecordingNotifier>>;

/// A user with one device.
#[derive(Clone, Copy)]
pub(super) struct Party {
    pub(super) user: UserId,
    pub(super) device: DeviceId,
}

/// The browser behind a subscription. It can read one message.
pub(super) struct Subscribed {
    path: String,
    browser: Browser,
    pub(super) who_key: WhoKey,
}

impl Subscribed {
    /// The one message to this browser, decrypted.
    pub(super) fn read(self, requests: &[Received]) -> Value {
        let mine: Vec<_> = requests.iter().filter(|one| self.got(one)).collect();
        assert_eq!(mine.len(), 1, "one message to {}", self.path);
        serde_json::from_slice(&self.browser.open(&mine[0].body)).unwrap()
    }

    fn got(&self, request: &Received) -> bool {
        request.line == format!("POST {} HTTP/1.1", self.path)
    }
}

pub(super) struct Env {
    database: Database,
    messaging: Arc<Messaging<InMemoryStore, SystemClock, Arc<RecordingNotifier>>>,
    pub(super) store: InMemoryStore,
    pub(super) server: PushServer,
    pub(super) metrics: Arc<Metrics>,
    pub(super) service: Arc<Service>,
}

/// The name of the endpoint that a request went to.
pub(super) fn name_of(request: &Received) -> &str {
    let path = request.line.split(' ').nth(1).unwrap();
    path.rsplit('/').next().unwrap()
}

impl Env {
    pub(super) async fn new() -> Self {
        Self::with(Timing::default(), |_| CREATED).await
    }

    /// `reply` decides by the name of the endpoint.
    pub(super) async fn with(
        timing: Timing,
        reply: impl Fn(&str) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let database = Database::new().await;
        let url = database.url();
        let store = InMemoryStore::default();
        let messaging = Arc::new(Messaging::new(
            store.clone(),
            SystemClock,
            Arc::new(RecordingNotifier::default()),
        ));
        let server = PushServer::start_with(move |request| reply(name_of(request))).await;
        let metrics = Arc::new(Metrics::new());
        let service = older(&url, &messaging, &metrics, timing).await;
        let service = Arc::new(service.with_push(push(&url, &store, &server, &metrics).await));
        Self {
            database,
            messaging,
            store,
            server,
            metrics,
            service,
        }
    }

    /// Another replica of this version.
    pub(super) async fn replica(&self) -> Service {
        let push = push(
            &self.database.url(),
            &self.store,
            &self.server,
            &self.metrics,
        )
        .await;
        self.older_replica().await.with_push(push)
    }

    /// Another replica that knows nothing of web push.
    pub(super) async fn older_replica(&self) -> Service {
        let url = self.database.url();
        older(&url, &self.messaging, &self.metrics, Timing::default()).await
    }

    pub(super) async fn redis(&self) -> redis::aio::MultiplexedConnection {
        let client = redis::Client::open(self.database.url()).unwrap();
        client.get_multiplexed_async_connection().await.unwrap()
    }

    pub(super) async fn user(&self) -> Party {
        let user = UserId::new();
        let device = self.device_of(user).await;
        Party { user, device }
    }

    pub(super) async fn device_of(&self, user: UserId) -> DeviceId {
        let device = DeviceId::new();
        let registered = self.messaging.device_registered(device, user).await;
        registered.unwrap();
        device
    }

    /// Two people who may call each other.
    pub(super) async fn friends(&self) -> (Party, Party) {
        let (one, other) = (self.user().await, self.user().await);
        self.befriend(one, other).await;
        (one, other)
    }

    pub(super) async fn befriend(&self, one: Party, other: Party) {
        let asked = self.messaging.contact_request(one.user, other.user).await;
        asked.unwrap();
        let accepted = self.messaging.contact_accept(other.user, one.user).await;
        accepted.unwrap();
    }

    /// Subscribes `party`'s device at the endpoint `name`. Doing it again gives it a new browser.
    pub(super) async fn subscribe(&self, party: Party, name: &str, kinds: PushKinds) -> Subscribed {
        let browser = Browser::new();
        let path = format!("/fcm/send/{name}");
        let subscription = PushSubscription {
            device: party.device,
            user: party.user,
            target: PushTarget {
                endpoint: format!("https://{HOST}{path}"),
                p256dh: browser.public_key.clone(),
                auth: AUTH_SECRET.to_vec(),
            },
            who_key: key_of(name),
            kinds,
        };
        let who_key = self.store.put_push_subscription(subscription, now()).await;
        Subscribed {
            path,
            browser,
            who_key: who_key.unwrap(),
        }
    }

    /// Subscribes `count` new devices of `party`, at endpoints that start with `name`.
    pub(super) async fn subscribe_many(&self, party: Party, name: &str, count: usize) {
        for number in 0..count {
            let device = self.device_of(party.user).await;
            self.subscribe(Party { device, ..party }, &format!("{name}-{number}"), ALL)
                .await;
        }
    }

    pub(super) async fn is_subscribed(&self, party: Party) -> bool {
        let stored = self
            .store
            .push_subscription(party.device, party.user, now());
        stored.await.unwrap().is_some()
    }

    /// Connects `party`'s device, with a live presence lease.
    pub(super) async fn online(&self, party: Party) -> v1::CallSync {
        let request = self.connected(party).await;
        self.service.attach(request).await.unwrap()
    }

    /// Connects `party`'s device and closes the connection again.
    pub(super) async fn lost(&self, party: Party) {
        let request = self.connected(party).await;
        self.service.attach(request.clone()).await.unwrap();
        self.service.detach(request).await.unwrap();
    }

    async fn connected(&self, party: Party) -> CallDeviceRequest {
        let connection = Uuid::now_v7();
        let now = self.service.redis().now().await.unwrap();
        let _: () = redis::cmd("ZADD")
            .arg(presence_conns_key(party.user.0))
            .arg(now + 90_000)
            .arg(connection.to_string())
            .query_async(&mut self.redis().await)
            .await
            .unwrap();
        CallDeviceRequest {
            user_id: id_bytes(party.user.0),
            device_id: id_bytes(party.device.0),
            connection_id: id_bytes(connection),
        }
    }

    /// Waits until the push service has `count` requests, for 20 seconds at most.
    pub(super) async fn arrived(&self, count: usize) {
        self.wait_until("the requests", || self.server.received().len() >= count)
            .await;
    }

    /// Waits until the metrics count `line`, for 20 seconds at most.
    pub(super) async fn counted(&self, line: &str) {
        self.wait_until(line, || self.metrics.render(None).contains(line))
            .await;
    }

    async fn wait_until(&self, what: &str, is_there: impl Fn() -> bool) {
        for _ in 0..2_000 {
            if is_there() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what} did not come");
    }

    /// Another replica whose pushes are planned over a Redis connection with a gate.
    pub(super) async fn gated_replica(&self) -> (Service, Gate) {
        let gate = Gate::start(&self.database.address()).await;
        let url = self.database.url_at(&gate.address);
        let push = push(&url, &self.store, &self.server, &self.metrics).await;
        (self.older_replica().await.with_push(push), gate)
    }

    /// The devices that ring for `call`.
    pub(super) async fn ringing(&self, call: Uuid) -> Vec<DeviceId> {
        let (stored, _) = self.service.redis().load(call).await.unwrap();
        let (_, record) = stored.expect("the call is there");
        let record: CallRecord = serde_json::from_str(&record).unwrap();
        record.ringing_devices
    }

    /// Waits until the push service has `count` requests, and a little longer for one too many.
    pub(super) async fn requests(&self, count: usize) -> Vec<Received> {
        self.arrived(count).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let received = self.server.received();
        let names: Vec<_> = received.iter().map(name_of).collect();
        assert_eq!(received.len(), count, "{names:?}");
        received
    }
}

/// A key that differs between endpoints.
fn key_of(name: &str) -> WhoKey {
    let mut key = [7; 32];
    for (place, byte) in key.iter_mut().zip(name.bytes()) {
        *place = byte;
    }
    WhoKey(key)
}

fn now() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now()
}

async fn older(
    url: &str,
    messaging: &Arc<Messaging<InMemoryStore, SystemClock, Arc<RecordingNotifier>>>,
    metrics: &Arc<Metrics>,
    timing: Timing,
) -> Service {
    CallService::new(
        Arc::clone(messaging),
        RedisCalls::connect(url).await.unwrap(),
        RedisNotifier::connect(url).await.unwrap(),
        timing,
        Arc::clone(metrics),
    )
}

async fn push(
    url: &str,
    store: &InMemoryStore,
    server: &PushServer,
    metrics: &Arc<Metrics>,
) -> CallPush<InMemoryStore> {
    CallPush::new(
        store.clone(),
        &RedisCalls::connect(url).await.unwrap(),
        PushClient::for_tests(server),
        Services::new([PushService::Google]),
        Arc::clone(metrics),
    )
}

async fn send(
    service: &Service,
    from: Party,
    frame: call_request::Frame,
) -> Result<CallReply, Status> {
    let request = CallRequest {
        user_id: id_bytes(from.user.0),
        device_id: id_bytes(from.device.0),
        frame: Some(frame),
    };
    service.call(request).await
}

/// Calls `to`; the reason when it does not ring.
pub(super) async fn invite(
    service: &Service,
    from: Party,
    to: Party,
    call: Uuid,
) -> Result<Option<v1::CallEndReason>, Status> {
    let invite = v1::CallInvite {
        call_id: id_bytes(call),
        callee_user_id: id_bytes(to.user.0),
        offer_sdp: OFFER.to_owned(),
        media: vec![CallMedia::Audio.into()],
    };
    let reply = send(service, from, call_request::Frame::Invite(invite)).await?;
    Ok(reply.ended.map(|ended| ended.reason()))
}

/// Calls `to`, which must ring.
pub(super) async fn ring(service: &Service, from: Party, to: Party) -> Uuid {
    let call = Uuid::now_v7();
    assert_eq!(invite(service, from, to, call).await.unwrap(), None);
    call
}

pub(super) async fn cancel(service: &Service, from: Party, call: Uuid) {
    let cancel = v1::CallCancel {
        call_id: id_bytes(call),
    };
    let sent = send(service, from, call_request::Frame::Cancel(cancel)).await;
    sent.unwrap();
}

pub(super) async fn accept(service: &Service, from: Party, call: Uuid) {
    let accept = v1::CallAccept {
        call_id: id_bytes(call),
        answer_sdp: OFFER.to_owned(),
    };
    let sent = send(service, from, call_request::Frame::Accept(accept)).await;
    sent.unwrap();
}

/// A candidate of the caller. Handling it writes the record of the call again.
pub(super) async fn trickle(service: &Service, from: Party, call: Uuid) {
    let ice = v1::CallIce {
        call_id: id_bytes(call),
        candidate: "candidate:1 1 udp 2122260223 192.0.2.1 54400 typ host".to_owned(),
        sdp_mid: Some("0".to_owned()),
        ..v1::CallIce::default()
    };
    let sent = send(service, from, call_request::Frame::Ice(ice)).await;
    sent.unwrap();
}
