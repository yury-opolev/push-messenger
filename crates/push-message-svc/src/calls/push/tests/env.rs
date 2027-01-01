//! Calls between the people of a [`World`].

use std::ops::Deref;
use std::sync::Arc;

use push_domain::calls::{CallRecord, Timing};
use push_domain::{DeviceId, InMemoryStore, PushKinds, RecordingNotifier, SystemClock};
use push_proto::internal::v1::{CallDeviceRequest, CallReply, CallRequest, call_request};
use push_proto::v1::{self, CallMedia};
use push_proto::{id_bytes, presence_conns_key};
use tonic::Status;
use uuid::Uuid;

use super::super::CallPush;
use crate::calls::{CallService, CallsApi, RedisCalls};
use crate::notify::RedisNotifier;
use crate::web_push::endpoint::{PushService, Services};
use crate::web_push::send::PushClient;
use crate::web_push::testing::gate::Gate;
use crate::web_push::testing::server::Reply;
pub(super) use crate::web_push::testing::world::{CREATED, GONE, Ground, Party, World, name_of};

const OFFER: &str =
    "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
/// The switches of a device that wants everything about calls.
pub(super) const ALL: PushKinds = PushKinds {
    calls: true,
    missed_calls: true,
    messages: false,
    sessions: push_domain::SessionKinds::UNCHOSEN,
};

pub(super) type Service = CallService<InMemoryStore, SystemClock, Arc<RecordingNotifier>>;

pub(super) struct Env {
    world: World<Arc<RecordingNotifier>>,
    pub(super) service: Arc<Service>,
}

impl Deref for Env {
    type Target = World<Arc<RecordingNotifier>>;

    fn deref(&self) -> &Self::Target {
        &self.world
    }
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
        let world = Ground::new(reply).await;
        let world = world.with_people(Arc::new(RecordingNotifier::default()));
        let service = older(&world, timing).await;
        let push = push(&world.database.url(), &world).await;
        Self {
            service: Arc::new(service.with_push(push)),
            world,
        }
    }

    /// Another replica of this version.
    pub(super) async fn replica(&self) -> Service {
        let push = push(&self.database.url(), self).await;
        self.older_replica().await.with_push(push)
    }

    /// Another replica that knows nothing of web push.
    pub(super) async fn older_replica(&self) -> Service {
        older(self, Timing::default()).await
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
            video_active: true,
        }
    }

    /// Another replica whose pushes are planned over a Redis connection with a gate.
    pub(super) async fn gated_replica(&self) -> (Service, Gate) {
        let gate = Gate::start(&self.database.address()).await;
        let url = self.database.url_at(&gate.address);
        let push = push(&url, self).await;
        (self.older_replica().await.with_push(push), gate)
    }

    /// The devices that ring for `call`.
    pub(super) async fn ringing(&self, call: Uuid) -> Vec<DeviceId> {
        let (stored, _) = self.service.redis().load(call).await.unwrap();
        let (_, record) = stored.expect("the call is there");
        let record: CallRecord = serde_json::from_str(&record).unwrap();
        record.ringing_devices
    }
}

async fn older(world: &World<Arc<RecordingNotifier>>, timing: Timing) -> Service {
    let url = world.database.url();
    CallService::new(
        Arc::clone(&world.messaging),
        RedisCalls::connect(&url).await.unwrap(),
        RedisNotifier::connect(&url).await.unwrap(),
        timing,
        Arc::clone(&world.metrics),
    )
}

async fn push(url: &str, ground: &Ground) -> CallPush<InMemoryStore> {
    CallPush::new(
        ground.store.clone(),
        &RedisCalls::connect(url).await.unwrap(),
        PushClient::for_tests(&ground.server),
        Services::new([PushService::Google]),
        Arc::clone(&ground.metrics),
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
        video_active: true,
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
    invite_with(service, (from, to), call, &[CallMedia::Audio]).await
}

async fn invite_with(
    service: &Service,
    (from, to): (Party, Party),
    call: Uuid,
    media: &[CallMedia],
) -> Result<Option<v1::CallEndReason>, Status> {
    let invite = v1::CallInvite {
        call_id: id_bytes(call),
        callee_user_id: id_bytes(to.user.0),
        offer_sdp: OFFER.to_owned(),
        media: media.iter().copied().map(i32::from).collect(),
    };
    let reply = send(service, from, call_request::Frame::Invite(invite)).await?;
    Ok(reply.ended.map(|ended| ended.reason()))
}

/// Calls `to`, which must ring.
pub(super) async fn ring(service: &Service, from: Party, to: Party) -> Uuid {
    ring_with(service, from, to, &[CallMedia::Audio]).await
}

/// The same with these media.
pub(super) async fn ring_with(
    service: &Service,
    from: Party,
    to: Party,
    media: &[CallMedia],
) -> Uuid {
    let call = Uuid::now_v7();
    let reply = invite_with(service, (from, to), call, media).await;
    assert_eq!(reply.unwrap(), None);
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
