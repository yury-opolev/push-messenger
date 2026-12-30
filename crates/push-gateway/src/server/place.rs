//! Who keeps the connection when there are two. The newest connection of a device wins. The
//! agent of a session has one place: another device is refused while the first is connected.
//! The place is a lease in Redis, so it is free again when its gateway died.

use std::time::Duration;

use prost::Message as _;
use push_proto::internal::v1::{Kick, KickReason};
use push_proto::{close, id_bytes, kick_channel, session_place_key};
use redis::aio::ConnectionManager;
use redis::{RedisResult, ToRedisArgs};
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;

use super::{App, REDIS_TIMEOUT};
use crate::connection_log::EndReason;
use crate::socket::{ClientSocket, Close, Closed, close_with};
use crate::tokens::Claims;

/// Three renewals, as for presence.
const LEASE: Duration = Duration::from_secs(90);
const RENEWAL: Duration = Duration::from_secs(30);

const SESSION_IN_USE: Close = Close::new(
    EndReason::SESSION_IN_USE,
    close::SESSION_IN_USE,
    "session_in_use: the session is open in another program",
);

/// Takes the place for a device (`ARGV[1]`) and its connection (`ARGV[2]`) for `ARGV[3]` ms: 0
/// when another device has it.
const TAKE: &str = r"
local held = redis.call('HGET', KEYS[1], 'device')
if held and held ~= ARGV[1] then return 0 end
redis.call('HSET', KEYS[1], 'device', ARGV[1], 'connection', ARGV[2])
redis.call('PEXPIRE', KEYS[1], ARGV[3])
return 1
";
/// As [`TAKE`], but a newer connection of the same device keeps the place.
const RENEW: &str = r"
local held = redis.call('HGET', KEYS[1], 'connection')
if held and held ~= ARGV[2] then return 0 end
redis.call('HSET', KEYS[1], 'device', ARGV[1], 'connection', ARGV[2])
redis.call('PEXPIRE', KEYS[1], ARGV[3])
return 1
";
/// Gives the place back, if the connection (`ARGV[2]`) still has it.
const LEAVE: &str = r"
if redis.call('HGET', KEYS[1], 'connection') ~= ARGV[2] then return 0 end
return redis.call('DEL', KEYS[1])
";

/// The place of a session agent, as one connection asks for it.
#[derive(Clone)]
struct Place {
    redis: ConnectionManager,
    user: Uuid,
    device: Uuid,
    connection: Uuid,
}

impl Place {
    async fn run(&self, script: &str, lease: Duration) -> RedisResult<bool> {
        let lease = u64::try_from(lease.as_millis()).unwrap_or(u64::MAX);
        let mut command = redis::cmd("EVAL");
        command.arg(script).arg(1).arg(session_place_key(self.user));
        command.arg(text(self.device)).arg(text(self.connection));
        command.arg(lease);
        // Each script gives the same answer when it runs twice.
        let command = &command;
        push_credentials::retry_if_dropped(|| async move {
            command.query_async(&mut self.redis.clone()).await
        })
        .await
    }

    /// [`Self::run`], or `None` when Redis does not answer in time.
    async fn bounded(&self, script: &str) -> Option<bool> {
        let answer = tokio::time::timeout(REDIS_TIMEOUT, self.run(script, LEASE)).await;
        let answer = answer.ok().and_then(Result::ok);
        if answer.is_none() {
            tracing::warn!(user = %self.user, "the place of a session could not be checked");
        }
        answer
    }

    /// Renews the lease. When it was lost, for example while Redis was away, and another device
    /// has the place now, this connection must go: it is told to close as after a takeover.
    async fn renew(&self) {
        if self.bounded(RENEW).await != Some(false) {
            return;
        }
        tracing::warn!(user = %self.user, device = %self.device, "the place of a session was lost");
        // A takeover closes the connections before the one it names. Newer ones of this device
        // stay.
        let next = Uuid::from_u128(self.connection.as_u128().saturating_add(1));
        if !kick_before(&self.redis, self.device, next).await {
            tracing::warn!(device = %self.device, "a connection without a place could not be closed");
        }
    }

    /// Keeps the place until `closed`, then gives it back.
    async fn keep(self, closed: CancellationToken) {
        loop {
            tokio::select! {
                () = closed.cancelled() => break,
                () = tokio::time::sleep(RENEWAL) => {}
            }
            self.renew().await;
        }
        self.bounded(LEAVE).await;
    }
}

fn text(id: Uuid) -> impl ToRedisArgs {
    id.to_string()
}

/// Lets a connection in. For the agent of a session (`one_device`) it takes the place, which
/// is given back when the guard drops; when another device has it, the socket is closed.
/// Without Redis the device is let in, as everywhere.
pub(super) async fn enter(
    app: &App,
    socket: &mut ClientSocket,
    (claims, connection): (&Claims, Uuid),
    one_device: bool,
) -> Result<Option<DropGuard>, Closed> {
    if !one_device {
        return Ok(None);
    }
    let place = Place {
        redis: app.redis.clone(),
        user: claims.user,
        device: claims.device,
        connection,
    };
    if place.bounded(TAKE).await == Some(false) {
        tracing::warn!(
            target: "security", event = "gateway.session.in_use", user_id = %claims.user,
            device_id = %claims.device, "a second device of a session was refused"
        );
        close_with(socket, SESSION_IN_USE).await;
        return Err(Closed);
    }
    let closed = CancellationToken::new();
    app.sessions.spawn(place.keep(closed.clone()));
    Ok(Some(closed.drop_guard()))
}

/// Tells any other connection of the device, on any gateway, to close: the newest
/// connection wins (spec §7.3). Best effort: without Redis two connections may coexist
/// for a while, which the client tolerates.
pub(super) async fn take_over(app: &App, device: Uuid, connection_id: Uuid) {
    tokio::select! {
        () = app.shutdown.cancelled() => {}
        was_told = kick_before(&app.redis, device, connection_id) => {
            if !was_told {
                tracing::warn!(%device, "could not announce the connection to other gateways");
            }
        }
    }
}

/// Closes the connections of `device` that are older than `connection`. `false` when Redis did
/// not take the message in time.
async fn kick_before(redis: &ConnectionManager, device: Uuid, connection: Uuid) -> bool {
    let kick = Kick {
        reason: KickReason::TakenOver.into(),
        connection_id: id_bytes(connection),
        ..Kick::default()
    };
    let mut command = redis::cmd("PUBLISH");
    command.arg(kick_channel(device)).arg(kick.encode_to_vec());
    // Sent again once if the connection had been closed: hearing it twice changes nothing.
    let command = &command;
    let publish = push_credentials::retry_if_dropped(|| async move {
        command.exec_async(&mut redis.clone()).await
    });
    matches!(
        tokio::time::timeout(REDIS_TIMEOUT, publish).await,
        Ok(Ok(()))
    )
}

#[cfg(test)]
mod tests {
    use testcontainers_modules::redis::Redis;
    use testcontainers_modules::testcontainers::ImageExt;
    use testcontainers_modules::testcontainers::runners::AsyncRunner;

    use futures_util::StreamExt;

    use super::*;

    #[tokio::test]
    async fn a_place_is_free_when_its_lease_ends_and_only_its_connection_gives_it_back() {
        let container = Redis::default().with_tag("7-alpine").start().await.unwrap();
        let port = container.get_host_port_ipv4(6379).await.unwrap();
        let client = redis::Client::open(format!("redis://127.0.0.1:{port}")).unwrap();
        let redis = client.get_connection_manager().await.unwrap();
        let user = Uuid::now_v7();
        let place = |device| Place {
            redis: redis.clone(),
            user,
            device,
            connection: Uuid::now_v7(),
        };
        let device = Uuid::now_v7();
        let (old, new, other) = (place(device), place(device), place(Uuid::now_v7()));
        let short = Duration::from_millis(300);

        assert_eq!(old.run(TAKE, LEASE).await, Ok(true));
        assert_eq!(other.run(TAKE, LEASE).await, Ok(false));
        assert_eq!(new.run(TAKE, LEASE).await, Ok(true));
        // The older connection of the device closes late.
        assert_eq!(old.run(RENEW, LEASE).await, Ok(false));
        assert_eq!(old.run(LEAVE, LEASE).await, Ok(false));
        assert_eq!(other.run(TAKE, LEASE).await, Ok(false));

        assert_eq!(new.run(RENEW, short).await, Ok(true));
        tokio::time::sleep(short * 2).await;
        assert_eq!(other.run(TAKE, LEASE).await, Ok(true));
        assert_eq!(other.run(LEAVE, LEASE).await, Ok(true));
        assert_eq!(new.run(TAKE, LEASE).await, Ok(true));
    }

    #[tokio::test]
    async fn a_connection_that_lost_its_place_to_another_device_is_closed() {
        let container = Redis::default().with_tag("7-alpine").start().await.unwrap();
        let port = container.get_host_port_ipv4(6379).await.unwrap();
        let client = redis::Client::open(format!("redis://127.0.0.1:{port}")).unwrap();
        let place = |redis: &ConnectionManager, user| Place {
            redis: redis.clone(),
            user,
            device: Uuid::now_v7(),
            connection: Uuid::now_v7(),
        };
        let mut redis = client.get_connection_manager().await.unwrap();
        let user = Uuid::now_v7();
        let (lost, other) = (place(&redis, user), place(&redis, user));
        let mut kicks = client.get_async_pubsub().await.unwrap();
        kicks.subscribe(kick_channel(lost.device)).await.unwrap();
        let mut kicks = kicks.on_message();

        assert_eq!(lost.run(TAKE, LEASE).await, Ok(true));
        lost.renew().await;
        let waited = Duration::from_millis(200);
        let nothing = tokio::time::timeout(waited, kicks.next()).await;
        assert!(nothing.is_err(), "it still has its place");

        // Redis came back without the lease, and the other device was first.
        let forget = redis::cmd("FLUSHALL").exec_async(&mut redis).await;
        forget.unwrap();
        assert_eq!(other.run(TAKE, LEASE).await, Ok(true));
        lost.renew().await;
        let told = tokio::time::timeout(Duration::from_secs(5), kicks.next()).await;
        let kick = Kick::decode(told.unwrap().unwrap().get_payload_bytes()).unwrap();
        assert_eq!(kick.reason(), KickReason::TakenOver);
        let newer = push_proto::id(&kick.connection_id).unwrap();
        assert!(lost.connection < newer && newer < Uuid::now_v7());
    }
}
