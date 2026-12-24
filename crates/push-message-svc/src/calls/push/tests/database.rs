//! One Redis for all tests that run at the same time (Docker must be running). Each test has a
//! database of its own in it.
//!
//! With a Redis for each test, Docker starts and stops so many containers that Redis can take
//! longer to answer on a busy computer than the service waits for it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use testcontainers_modules::redis::Redis;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tokio::sync::Mutex;

/// More than there are tests.
const DATABASES: usize = 1_000;

/// The container, while a test uses it. The last test stops it.
static SHARED: Mutex<Weak<Shared>> = Mutex::const_new(Weak::new());
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Shared {
    _container: ContainerAsync<Redis>,
    address: String,
}

/// An empty database.
pub(super) struct Database {
    shared: Arc<Shared>,
    number: usize,
}

impl Database {
    pub(super) async fn new() -> Self {
        let mut running = SHARED.lock().await;
        let shared = match running.upgrade() {
            Some(shared) => shared,
            None => Arc::new(start().await),
        };
        *running = Arc::downgrade(&shared);
        Self {
            shared,
            number: NEXT.fetch_add(1, Ordering::Relaxed) % DATABASES,
        }
    }

    pub(super) fn address(&self) -> String {
        self.shared.address.clone()
    }

    pub(super) fn url(&self) -> String {
        self.url_at(&self.shared.address)
    }

    /// The URL of this database for somebody who connects to `address`.
    pub(super) fn url_at(&self, address: &str) -> String {
        format!("redis://{address}/{}", self.number)
    }
}

async fn start() -> Shared {
    let databases = DATABASES.to_string();
    let container = Redis::default()
        .with_tag("7-alpine")
        .with_cmd(["redis-server", "--databases", &databases])
        .start();
    let container = container.await.expect("start Redis (is Docker running?)");
    let port = port_of(&container).await;
    Shared {
        _container: container,
        address: format!("127.0.0.1:{port}"),
    }
}

/// The port of Redis. Docker names it a little late when many containers start at once.
async fn port_of(container: &ContainerAsync<Redis>) -> u16 {
    for _ in 0..50 {
        if let Ok(port) = container.get_host_port_ipv4(6379).await {
            return port;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("Docker names no port for Redis");
}
