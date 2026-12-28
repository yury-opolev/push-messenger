//! The `call.ended` entry when no `tracing` subscriber is set. `tracing` then hands the event to
//! the `log` crate and builds its fields a second time for that logger. A subscriber in any other
//! test would switch that off for the whole process, so this file is a test binary of its own and
//! never sets one. With a subscriber: `src/calls/ending/tests.rs`. A real Redis is needed (Docker
//! must be running).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use push_domain::calls::Timing;
use push_domain::{DeviceId, InMemoryStore, Messaging, RecordingNotifier, SystemClock, UserId};
use push_message_svc::{CallService, CallsApi as _, Metrics, RedisCalls, RedisNotifier};
use push_proto::internal::v1::{CallDeviceRequest, CallRequest, call_request::Frame};
use push_proto::v1::{self, CallMedia};
use push_proto::{id_bytes, presence_conns_key};
use testcontainers_modules::redis::Redis;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use tracing::log::{Level, LevelFilter, Log, Metadata, Record};
use uuid::Uuid;

const SDP: &str =
    "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";

/// Every record of target `security` about the end of a call.
static RECORDS: Mutex<Vec<(Level, String)>> = Mutex::new(Vec::new());

struct Recorder;

impl Log for Recorder {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target() == "security"
    }

    fn log(&self, record: &Record<'_>) {
        let text = record.args().to_string();
        if text.contains("call.ended") {
            RECORDS.lock().unwrap().push((record.level(), text));
        }
    }

    fn flush(&self) {}
}

type Messages = Messaging<InMemoryStore, SystemClock, Arc<RecordingNotifier>>;

/// Alice calls Bob, who is online.
struct Pair {
    service: CallService<InMemoryStore, SystemClock, Arc<RecordingNotifier>>,
    alice: (UserId, DeviceId),
    bob: (UserId, DeviceId),
}

impl Pair {
    async fn new(url: &str) -> Self {
        let notifier = Arc::new(RecordingNotifier::default());
        let messaging = Arc::new(Messaging::new(
            InMemoryStore::default(),
            SystemClock,
            notifier,
        ));
        let (alice, bob) = (party(&messaging).await, party(&messaging).await);
        messaging.contact_request(alice.0, bob.0).await.unwrap();
        messaging.contact_accept(bob.0, alice.0).await.unwrap();
        let timing = Timing {
            ring_ms: 3_000,
            ..Timing::default()
        };
        let service = CallService::new(
            messaging,
            RedisCalls::connect(url).await.unwrap(),
            RedisNotifier::connect(url).await.unwrap(),
            timing,
            Arc::new(Metrics::new()),
        );
        let pair = Self {
            service,
            alice,
            bob,
        };
        pair.connect_bob(url).await;
        pair
    }

    async fn connect_bob(&self, url: &str) {
        let connection = Uuid::now_v7();
        let client = redis::Client::open(url).unwrap();
        let mut redis = client.get_multiplexed_async_connection().await.unwrap();
        let now = self.service.redis().now().await.unwrap();
        let _: () = redis::cmd("ZADD")
            .arg(presence_conns_key(self.bob.0.0))
            .arg(now + 90_000)
            .arg(connection.to_string())
            .query_async(&mut redis)
            .await
            .unwrap();
        let request = CallDeviceRequest {
            user_id: id_bytes(self.bob.0.0),
            device_id: id_bytes(self.bob.1.0),
            connection_id: id_bytes(connection),
            video_active: false,
        };
        self.service.attach(request).await.unwrap();
    }

    async fn send(&self, from: (UserId, DeviceId), frame: Frame) {
        let request = CallRequest {
            user_id: id_bytes(from.0.0),
            device_id: id_bytes(from.1.0),
            frame: Some(frame),
            video_active: false,
        };
        let reply = self.service.call(request).await.unwrap();
        assert!(reply.ended.is_none());
    }

    async fn ring(&self) -> Uuid {
        let call = Uuid::now_v7();
        let invite = v1::CallInvite {
            call_id: id_bytes(call),
            callee_user_id: id_bytes(self.bob.0.0),
            offer_sdp: SDP.to_owned(),
            media: vec![CallMedia::Audio.into()],
        };
        self.send(self.alice, Frame::Invite(invite)).await;
        call
    }

    /// Lets the call ring until nobody answered in time. That is up to the clock of Redis, which
    /// can differ a little from ours.
    async fn ring_out(&self) {
        for _ in 0..100 {
            if self.service.sweep_once().await.unwrap() == 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("the call still rings");
    }

    /// The entry of `call` up to its reason.
    fn start_of_entry(&self, call: Uuid) -> String {
        let (alice, bob) = (self.alice.0.0, self.bob.0.0);
        format!("a call ended event=\"call.ended\" call_id={call} caller={alice} callee={bob} ")
    }
}

async fn party(messaging: &Messages) -> (UserId, DeviceId) {
    let (user, device) = (UserId::new(), DeviceId::new());
    messaging.device_registered(device, user).await.unwrap();
    (user, device)
}

/// The one entry since the last time, without `start`.
fn rest_of_entry(start: &str) -> String {
    let entries = std::mem::take(&mut *RECORDS.lock().unwrap());
    let [(Level::Info, text)] = entries.as_slice() else {
        panic!("not one entry: {entries:?}");
    };
    let rest = text.strip_prefix(start);
    rest.unwrap_or_else(|| panic!("{text}")).to_owned()
}

#[tokio::test]
async fn an_end_is_logged_to_the_log_crate_without_a_subscriber() {
    tracing::log::set_logger(&Recorder).expect("no other logger");
    tracing::log::set_max_level(LevelFilter::Info);
    let container = Redis::default().with_tag("7-alpine").start().await;
    let container = container.expect("start Redis (is Docker running?)");
    let port = container.get_host_port_ipv4(6379).await.unwrap();
    let pair = Pair::new(&format!("redis://127.0.0.1:{port}")).await;

    let answered = pair.ring().await;
    let accept = v1::CallAccept {
        call_id: id_bytes(answered),
        answer_sdp: SDP.to_owned(),
    };
    pair.send(pair.bob, Frame::Accept(accept)).await;
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let hangup = v1::CallHangup {
        call_id: id_bytes(answered),
        ..v1::CallHangup::default()
    };
    pair.send(pair.alice, Frame::Hangup(hangup)).await;

    let rest = rest_of_entry(&pair.start_of_entry(answered));
    let seconds = rest
        .strip_prefix("reason=\"completed\" duration_s=")
        .and_then(|rest| rest.strip_suffix(" answered=true"))
        .unwrap_or_else(|| panic!("{rest}"));
    assert!(seconds.parse::<u32>().unwrap() >= 1, "{seconds}");

    let missed = pair.ring().await;
    pair.ring_out().await;

    let rest = rest_of_entry(&pair.start_of_entry(missed));
    assert_eq!(rest, "reason=\"missed\" duration_s=0 answered=false");
}
