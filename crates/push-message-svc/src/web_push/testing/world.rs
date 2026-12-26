//! People with subscribed devices, a push service on this machine and a real Redis (Docker must be
//! running).

use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;

use push_domain::{
    DeviceId, InMemoryStore, Messaging, Notifier, PushKinds, PushSubscription,
    PushSubscriptionStore, PushTarget, SystemClock, UserId, WhoKey,
};
use serde_json::Value;

use super::browser::{AUTH_SECRET, Browser};
use super::database::Database;
use super::server::{HOST, PushServer, Received, Reply};
use crate::metrics::Metrics;

pub(crate) const CREATED: Reply = Reply::Head("HTTP/1.1 201 Created");
pub(crate) const GONE: Reply = Reply::Head("HTTP/1.1 410 Gone");

/// A user with one device.
#[derive(Clone, Copy)]
pub(crate) struct Party {
    pub(crate) user: UserId,
    pub(crate) device: DeviceId,
}

/// The browser behind a subscription. It can read one message.
pub(crate) struct Subscribed {
    path: String,
    browser: Browser,
    pub(crate) who_key: WhoKey,
}

impl Subscribed {
    /// The one message to this browser, decrypted.
    pub(crate) fn read(self, requests: &[Received]) -> Value {
        let mine: Vec<_> = requests.iter().filter(|one| self.got(one)).collect();
        assert_eq!(mine.len(), 1, "one message to {}", self.path);
        serde_json::from_slice(&self.browser.open(&mine[0].body)).unwrap()
    }

    fn got(&self, request: &Received) -> bool {
        request.line == format!("POST {} HTTP/1.1", self.path)
    }
}

/// The name of the endpoint that a request went to.
pub(crate) fn name_of(request: &Received) -> &str {
    let path = request.line.split(' ').nth(1).unwrap();
    path.rsplit('/').next().unwrap()
}

/// The places around the service.
pub(crate) struct Ground {
    pub(crate) database: Database,
    pub(crate) store: InMemoryStore,
    pub(crate) server: PushServer,
    pub(crate) metrics: Arc<Metrics>,
}

/// A [`Ground`] with people on it, whose core tells `N`.
pub(crate) struct World<N> {
    ground: Ground,
    pub(crate) messaging: Arc<Messaging<InMemoryStore, SystemClock, N>>,
}

impl<N> Deref for World<N> {
    type Target = Ground;

    fn deref(&self) -> &Ground {
        &self.ground
    }
}

impl Ground {
    /// `reply` decides by the name of the endpoint.
    pub(crate) async fn new(reply: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        Self {
            database: Database::new().await,
            store: InMemoryStore::default(),
            server: PushServer::start_with(move |request| reply(name_of(request))).await,
            metrics: Arc::new(Metrics::new()),
        }
    }

    pub(crate) fn with_people<N: Notifier>(self, notifier: N) -> World<N> {
        let messaging = Messaging::new(self.store.clone(), SystemClock, notifier);
        World {
            ground: self,
            messaging: Arc::new(messaging),
        }
    }

    pub(crate) async fn redis(&self) -> redis::aio::MultiplexedConnection {
        let client = redis::Client::open(self.database.url()).unwrap();
        client.get_multiplexed_async_connection().await.unwrap()
    }

    /// Waits until the push service has `count` requests, for 20 seconds at most.
    pub(crate) async fn arrived(&self, count: usize) {
        self.wait_until("the requests", || self.server.received().len() >= count)
            .await;
    }

    /// Waits until the metrics count `line`, for 20 seconds at most.
    pub(crate) async fn counted(&self, line: &str) {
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

    /// Waits until the push service has `count` requests, and a little longer for one too many.
    pub(crate) async fn requests(&self, count: usize) -> Vec<Received> {
        self.arrived(count).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let received = self.server.received();
        let names: Vec<_> = received.iter().map(name_of).collect();
        assert_eq!(received.len(), count, "{names:?}");
        received
    }
}

impl<N: Notifier> World<N> {
    pub(crate) async fn user(&self) -> Party {
        let user = UserId::new();
        let device = self.device_of(user).await;
        Party { user, device }
    }

    pub(crate) async fn device_of(&self, user: UserId) -> DeviceId {
        let device = DeviceId::new();
        let registered = self.messaging.device_registered(device, user).await;
        registered.unwrap();
        device
    }

    /// Two people who may call each other.
    pub(crate) async fn friends(&self) -> (Party, Party) {
        let (one, other) = (self.user().await, self.user().await);
        self.befriend(one, other).await;
        (one, other)
    }

    pub(crate) async fn befriend(&self, one: Party, other: Party) {
        let asked = self.messaging.contact_request(one.user, other.user).await;
        asked.unwrap();
        let accepted = self.messaging.contact_accept(other.user, one.user).await;
        accepted.unwrap();
    }

    /// Subscribes `party`'s device at the endpoint `name`. Doing it again gives it a new browser.
    pub(crate) async fn subscribe(&self, party: Party, name: &str, kinds: PushKinds) -> Subscribed {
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
    pub(crate) async fn subscribe_many(
        &self,
        party: Party,
        name: &str,
        count: usize,
        kinds: PushKinds,
    ) {
        for number in 0..count {
            let device = self.device_of(party.user).await;
            self.subscribe(
                Party { device, ..party },
                &format!("{name}-{number}"),
                kinds,
            )
            .await;
        }
    }

    pub(crate) async fn is_subscribed(&self, party: Party) -> bool {
        let stored = self
            .store
            .push_subscription(party.device, party.user, now());
        stored.await.unwrap().is_some()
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
