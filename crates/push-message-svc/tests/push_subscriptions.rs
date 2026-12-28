//! `PushSubscriptions` as the running service serves it, on real Postgres and Redis (Docker
//! must be running): behind auth-svc's token, and off until it is configured.

use std::time::Duration;

use push_domain::{DeviceId, Messaging, RecordingNotifier, SystemClock, UserId};
use push_message_svc::{Config, Listeners, serve};
use push_proto::id_bytes;
use push_proto::internal::v1::call_request::Frame;
use push_proto::internal::v1::messaging_client::MessagingClient;
use push_proto::internal::v1::push_subscriptions_client::PushSubscriptionsClient;
use push_proto::internal::v1::{
    CallRequest, PushDevice, PushSubscriptionState, PushSwitches, PutPushSubscriptionRequest,
};
use push_proto::v1::{CallEndReason, CallInvite, CallMedia};
use push_store::{PgStore, StoreOptions};
use rcgen::KeyPair;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::redis::Redis;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tonic::{Code, Request, Response, Status};
use uuid::Uuid;

const OFFER: &str =
    "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";

const DIRECTORY_TOKEN: &str = "directory-token-for-the-push-tests-0123";
const MESSAGING_TOKEN: &str = "messaging-token-for-the-push-tests-0123";
const ANY_PORT: &str = "127.0.0.1:0";
/// A name of the push service of Apple that cannot exist: a label has at most 63 characters. So
/// the push fails on this machine and nothing leaves it.
const NOWHERE: &str = concat!(
    "https://no-name-in-the-dns-is-as-long-as-this-one-0123456789-0123456789",
    ".push.apple.com/x"
);

fn database_url(port: u16) -> String {
    format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres")
}

/// The settings of a server with web push, without its key.
const WEB_PUSH: [(&str, &str); 3] = [
    ("PUSH_CALLS_ENABLED", "1"),
    ("PUSH_WEB_PUSH_ENABLED", "true"),
    ("PUSH_WEB_PUSH_SUBJECT", "https://push.example.com"),
];

fn config(postgres: u16, redis: u16, more: &[(&str, &str)]) -> Config {
    let database = database_url(postgres);
    let redis = format!("redis://127.0.0.1:{redis}");
    Config::from_lookup(|name| {
        let value = match name {
            "PUSH_DATABASE_URL" => &database,
            "PUSH_REDIS_URL" => &redis,
            "PUSH_DIRECTORY_TOKEN" => DIRECTORY_TOKEN,
            "PUSH_MESSAGING_TOKEN" => MESSAGING_TOKEN,
            name if name.ends_with("_ADDR") => ANY_PORT,
            _ => more.iter().find(|(known, _)| *known == name)?.1,
        };
        Some(value.to_owned())
    })
    .unwrap()
}

async fn is_ready(address: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect(address).await else {
        return false;
    };
    let request = "GET /readyz HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n";
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer.starts_with("HTTP/1.1 200")
}

/// The service on datastores of its own.
struct Running {
    _postgres: ContainerAsync<Postgres>,
    _redis: ContainerAsync<Redis>,
    database: String,
    directory: String,
    messaging: String,
    shutdown: CancellationToken,
    server: JoinHandle<anyhow::Result<()>>,
}

impl Running {
    async fn start(more: &[(&str, &str)]) -> Self {
        let postgres = Postgres::default().with_tag("17-alpine").start();
        let postgres = postgres.await.expect("start Postgres (is Docker running?)");
        let redis = Redis::default().with_tag("7-alpine").start();
        let redis = redis.await.expect("start Redis");
        let postgres_port = postgres.get_host_port_ipv4(5432).await.unwrap();
        let redis_port = redis.get_host_port_ipv4(6379).await.unwrap();
        let config = config(postgres_port, redis_port, more);
        let listeners = Listeners::bind(&config).await.unwrap();
        let health = listeners.health.local_addr().unwrap().to_string();
        let shutdown = CancellationToken::new();
        let running = Self {
            _postgres: postgres,
            _redis: redis,
            database: database_url(postgres_port),
            directory: format!("http://{}", listeners.directory.local_addr().unwrap()),
            messaging: format!("http://{}", listeners.messaging.local_addr().unwrap()),
            shutdown: shutdown.clone(),
            server: tokio::spawn(serve(config, listeners, shutdown)),
        };
        while !is_ready(&health).await {
            assert!(!running.server.is_finished(), "the service stopped");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        running
    }

    async fn get(
        &self,
        token: Option<&str>,
        device: PushDevice,
    ) -> Result<PushSubscriptionState, Status> {
        let client = PushSubscriptionsClient::connect(self.directory.clone()).await;
        let mut request = Request::new(device);
        if let Some(token) = token {
            authorize(&mut request, token);
        }
        client.unwrap().get(request).await.map(Response::into_inner)
    }

    async fn refusal(&self, token: Option<&str>) -> Code {
        let answer = self.get(token, PushDevice::default()).await;
        answer.unwrap_err().code()
    }

    async fn subscribe(&self, party: Party, endpoint: &str) -> Result<(), Status> {
        let mut request = Request::new(PutPushSubscriptionRequest {
            device: Some(party.push_device()),
            endpoint: endpoint.to_owned(),
            p256dh: KeyPair::generate().unwrap().public_key_raw().to_vec(),
            auth: vec![7; 16],
            switches: Some(PushSwitches {
                calls: true,
                ..PushSwitches::default()
            }),
        });
        authorize(&mut request, DIRECTORY_TOKEN);
        let client = PushSubscriptionsClient::connect(self.directory.clone()).await;
        client.unwrap().put(request).await.map(drop)
    }

    /// Calls `callee`; the reason when it does not ring.
    async fn call(&self, caller: Party, callee: Party) -> Option<CallEndReason> {
        let invite = CallInvite {
            call_id: id_bytes(Uuid::now_v7()),
            callee_user_id: id_bytes(callee.user.0),
            offer_sdp: OFFER.to_owned(),
            media: vec![CallMedia::Audio.into()],
        };
        let mut request = Request::new(CallRequest {
            user_id: id_bytes(caller.user.0),
            device_id: id_bytes(caller.device.0),
            frame: Some(Frame::Invite(invite)),
            video_active: false,
        });
        authorize(&mut request, MESSAGING_TOKEN);
        let client = MessagingClient::connect(self.messaging.clone()).await;
        let reply = client.unwrap().call(request).await.unwrap().into_inner();
        reply.ended.map(|ended| ended.reason())
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.server.await.unwrap().unwrap();
    }
}

fn authorize<T>(request: &mut Request<T>, token: &str) {
    let bearer = format!("Bearer {token}").parse().unwrap();
    request.metadata_mut().insert("authorization", bearer);
}

/// A user with one device.
#[derive(Clone, Copy)]
struct Party {
    user: UserId,
    device: DeviceId,
}

impl Party {
    fn push_device(self) -> PushDevice {
        PushDevice {
            device_id: id_bytes(self.device.0),
            user_id: id_bytes(self.user.0),
        }
    }
}

/// Two people who may call each other.
async fn friends(database: &str) -> [Party; 2] {
    let store = PgStore::connect(database, &StoreOptions::default()).await;
    let messaging = Messaging::new(store.unwrap(), SystemClock, RecordingNotifier::default());
    let people = [(); 2].map(|()| Party {
        user: UserId::new(),
        device: DeviceId::new(),
    });
    for party in people {
        let registered = messaging.device_registered(party.device, party.user).await;
        registered.unwrap();
    }
    let [one, other] = people;
    messaging
        .contact_request(one.user, other.user)
        .await
        .unwrap();
    messaging
        .contact_accept(other.user, one.user)
        .await
        .unwrap();
    people
}

#[tokio::test]
async fn the_service_is_behind_the_directory_token_and_off_by_default() {
    let running = Running::start(&[]).await;

    assert_eq!(running.refusal(None).await, Code::Unauthenticated);
    assert_eq!(running.refusal(Some("wrong")).await, Code::Unauthenticated);
    assert_eq!(
        running.refusal(Some(DIRECTORY_TOKEN)).await,
        Code::Unimplemented
    );

    running.stop().await;
}

/// The device is not connected, so without web push the answer would be `UNREACHABLE`.
#[tokio::test]
async fn with_a_key_a_device_subscribes_and_a_closed_app_rings() {
    let key = KeyPair::generate().unwrap().serialize_pem();
    let mut settings = WEB_PUSH.to_vec();
    settings.push(("PUSH_WEB_PUSH_PRIVATE_KEY", &key));
    let running = Running::start(&settings).await;
    let [alice, bob] = friends(&running.database).await;

    let state = running.get(Some(DIRECTORY_TOKEN), bob.push_device()).await;
    // 65 bytes in base64url.
    assert_eq!(state.unwrap().public_key.len(), 87);
    assert_eq!(
        running.call(alice, bob).await,
        Some(CallEndReason::Unreachable)
    );
    running.subscribe(bob, NOWHERE).await.unwrap();
    assert_eq!(running.call(alice, bob).await, None);

    running.stop().await;
}

/// Google is a known service, but this server does not use it. A device there would never ring.
#[tokio::test]
async fn a_device_subscribes_only_at_a_service_that_is_switched_on() {
    let key = KeyPair::generate().unwrap().serialize_pem();
    let mut settings = WEB_PUSH.to_vec();
    settings.push(("PUSH_WEB_PUSH_PRIVATE_KEY", &key));
    settings.push(("PUSH_WEB_PUSH_SERVICES", "apple"));
    let running = Running::start(&settings).await;
    let [_, bob] = friends(&running.database).await;

    let at_google = running.subscribe(bob, "https://fcm.googleapis.com/fcm/send/x");
    assert_eq!(at_google.await.unwrap_err().code(), Code::InvalidArgument);
    running.subscribe(bob, NOWHERE).await.unwrap();

    running.stop().await;
}
