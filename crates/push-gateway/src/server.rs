//! Running the gateway: the WebSocket endpoint, one task per connection, the token keys,
//! the health endpoints and graceful shutdown.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use prost::Message as _;
use push_credentials::startup::{redis_permanent, retry};
use push_credentials::{
    AuthMode, AzureConfig, RedisConnector, Rejected, ReloadableSecret, SecretReloader,
};
use push_proto::internal::v1::attachments_client::AttachmentsClient;
use push_proto::internal::v1::messaging_client::MessagingClient;
use push_proto::internal::v1::{
    AckRequest, ActivityRequest, CallDeviceRequest, CallRequest, DeleteRequest, EditRequest,
    IdentifyRequest, IdentifyResponse, Kick, KickReason, ReadUpToRequest, RequestCall, SendRequest,
    SyncRequest,
};
use push_proto::v1::frame::Body;
use push_proto::v1::{
    Activity, ActivityState, AuthExpiring, CallError, Capability, Error, ErrorCode, SendAck,
};
use push_proto::{MAX_FRAME_BYTES, close, encode_frame, error_from_status, id_bytes, kick_channel};
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use tokio::net::TcpListener;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::Interceptor;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::{Channel, Endpoint};
use uuid::Uuid;

use crate::activity::ActivityLimiter;
use crate::attachments::{Attachments, DOWNLOADS_PER_USER, UserDownloads};
use crate::config::{Config, messaging_token};
use crate::drain::Drain;
use crate::fallback;
use crate::hub::{Hub, Membership, Signal};
use crate::limits::{Action, FrameBudget, Limits, RedisCounter, Refused, Subject};
use crate::presence::{self, PresenceContext};
use crate::session::{CallFrame, RetryDelay, Session, Step, error_frame};
use crate::tokens::{Claims, TokenError, Verifier};

/// The first frame must be `Identify`, within this time (spec §7.1).
const IDENTIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long shutdown waits for connections to close.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// `AuthExpiring` comes this long before the token expires (spec §7.3).
const EXPIRY_WARNING: Duration = Duration::from_secs(60);
/// A connection must send a valid `ReAuth` by this long after its token expired, or it is
/// closed with 4002 (spec §7.3).
const REAUTH_GRACE: Duration = Duration::from_secs(30);
/// How often the token keys are fetched again: auth-svc lets clients cache them 5 minutes.
const KEYS_REFRESH: Duration = Duration::from_secs(300);
/// How soon to fetch the keys again after a failed fetch.
const KEYS_RETRY: Duration = Duration::from_secs(2);
/// How long a Redis command (other than the subscriber's) may take.
const REDIS_TIMEOUT: Duration = Duration::from_millis(500);
/// How long sending one frame may take; a client that does not read is cut off.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long closing a connection may take: sending the close frame and hearing the
/// client's answer.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Every connection syncs this often even without a ring, so entries arrive while Redis
/// is lost or a notification was (spec §12, test 4).
const SWEEP_INTERVAL: Duration = Duration::from_secs(300);
/// How long each idle announcement of a closed connection may take.
const IDLE_ON_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long an upload to message-svc may take, from the first byte to its answer.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// The largest answer the gateway takes from message-svc's Messaging API.
const MAX_MESSAGING_DECODE_BYTES: usize = 8 * 1024 * 1024;
/// How long telling message-svc that a calls-active connection closed may take.
const DETACH_TIMEOUT: Duration = Duration::from_secs(2);

/// message-svc's `Messaging` API, every call carrying the gateway's internal token.
pub(crate) type MessagingApi = MessagingClient<InterceptedService<Channel, BearerToken>>;

/// Puts `authorization: Bearer <token>` on every call. message-svc compares it in
/// constant time and refuses `Messaging` calls without it: they act as any user. The
/// token is read at every call, so a reloaded one is sent at once.
#[derive(Clone)]
pub(crate) struct BearerToken(ReloadableSecret<MetadataValue<Ascii>>);

impl Interceptor for BearerToken {
    fn call(
        &mut self,
        mut request: tonic::Request<()>,
    ) -> Result<tonic::Request<()>, tonic::Status> {
        let bearer = MetadataValue::clone(&self.0.current());
        request.metadata_mut().insert("authorization", bearer);
        Ok(request)
    }
}

/// `authorization` metadata presenting the Messaging token, checked like at start-up;
/// never indexed by HTTP/2 or shown in header dumps.
fn bearer(token: &str) -> Result<MetadataValue<Ascii>, String> {
    messaging_token(token)?;
    let mut bearer: MetadataValue<Ascii> = format!("Bearer {token}")
        .parse()
        .map_err(|_| "PUSH_MESSAGING_TOKEN is not fit for a header".to_owned())?;
    bearer.set_sensitive(true);
    Ok(bearer)
}

#[derive(Clone)]
struct App {
    config: Arc<Config>,
    messaging: MessagingApi,
    verifier: Verifier,
    hub: Hub,
    /// Publishes takeovers on `kick:{device_id}`.
    redis: ConnectionManager,
    limits: Limits,
    presence: PresenceContext,
    sessions: TaskTracker,
    drain: Arc<Drain>,
    shutdown: CancellationToken,
}

/// The connection was closed, or must be.
struct Closed;

/// Runs the gateway until `shutdown` is cancelled. Then it stops accepting connections,
/// closes every open one with 4005, and waits up to 10 s for them to finish.
pub async fn serve(
    config: Config,
    listener: TcpListener,
    health: TcpListener,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    // HTTP/2 pings find a message-svc connection that died without a word (a half-open
    // TCP connection), so calls do not wait for a peer that is gone.
    let endpoint = Endpoint::from_shared(config.message_svc_url.clone())?
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(10))
        .http2_keep_alive_interval(Duration::from_secs(30))
        .keep_alive_timeout(Duration::from_secs(10))
        .keep_alive_while_idle(true)
        .tcp_keepalive(Some(Duration::from_secs(60)));
    let reloader = SecretReloader::new(config.reload.clone());
    let token = reloader
        .watch(
            ("PUSH_MESSAGING_TOKEN", &config.messaging_token),
            None,
            |primary, _| bearer(primary).map_err(|_| Rejected::Primary),
        )
        .map_err(crate::config::problem)?;
    // Uploads stream for as long as the client takes to send its image.
    let uploads = endpoint.clone().timeout(UPLOAD_TIMEOUT).connect_lazy();
    let attachments_api = AttachmentsClient::with_interceptor(uploads, BearerToken(token.clone()));
    // message-svc keeps sync batches within 2 MiB; the margin covers an older replica.
    let messaging = MessagingClient::with_interceptor(endpoint.connect_lazy(), BearerToken(token))
        .max_decoding_message_size(MAX_MESSAGING_DECODE_BYTES);
    push_credentials::install_crypto_provider();
    let azure = config
        .azure
        .as_ref()
        .map(AzureConfig::source)
        .transpose()
        .context("the Azure identity")?;
    // `OpenError` never contains the URL, which carries the Redis password.
    let redis = RedisConnector::open(&config.redis, azure.as_ref(), shutdown.clone())
        .await
        .context("Redis credentials")?;
    // In Entra mode the lazy publisher and the background subscriber would hide a refused
    // token or certificate forever: prove one signed-in connection first. An unreachable
    // Redis is retried; password mode keeps the lazy start.
    if config.redis.mode() == AuthMode::AzureEntra {
        let fatal = |error: &anyhow::Error| redis_permanent(error);
        let checked = retry(
            "redis",
            Duration::from_secs(2),
            &shutdown,
            &fatal,
            || async {
                let mut connection = redis
                    .connection_manager(ConnectionManagerConfig::new())
                    .await?;
                redis::cmd("PING")
                    .query_async::<String>(&mut connection)
                    .await?;
                anyhow::Ok(())
            },
        )
        .await?;
        if checked.is_none() {
            return Ok(());
        }
    }
    let commands = ConnectionManagerConfig::new()
        .set_connection_timeout(Some(REDIS_TIMEOUT))
        .set_response_timeout(Some(REDIS_TIMEOUT))
        .set_number_of_retries(1);
    let publisher = redis
        .connection_manager_lazy(commands)
        .map_err(|_| anyhow::anyhow!("PUSH_REDIS_URL is not a valid Redis URL"))?;
    let (hub, subscriber) = Hub::start(redis, shutdown.clone());
    let verifier = Verifier::new(config.jwks_url(), &config.token_audience);
    let keys = tokio::spawn(refresh_keys(verifier.clone(), shutdown.clone()));
    let sessions = TaskTracker::new();
    let presence = PresenceContext::new(
        publisher.clone(),
        messaging.clone(),
        config.presence_grace,
        shutdown.clone(),
        sessions.clone(),
    );
    let listen_addr = config.listen_addr;
    let call_attempts = config.call_attempts_per_hour;
    let attachments = config.attachments.then(|| Attachments {
        api: attachments_api,
        verifier: verifier.clone(),
        max_bytes: config.attachment_max_bytes,
        max_concurrent_requests: config.attachment_max_concurrent_requests,
        downloads: UserDownloads::new(DOWNLOADS_PER_USER),
    });
    let app = App {
        config: Arc::new(config),
        messaging,
        verifier: verifier.clone(),
        hub: hub.clone(),
        limits: Limits::new(Arc::new(RedisCounter::new(
            publisher.clone(),
            shutdown.clone(),
        )))
        .with_call_attempts(call_attempts),
        redis: publisher,
        presence,
        sessions: sessions.clone(),
        drain: Arc::default(),
        shutdown: shutdown.clone(),
    };

    let reload_task = reloader.spawn(shutdown.clone());
    if let Some(interval) = reloader.interval() {
        tracing::info!(
            interval_seconds = interval.as_secs(),
            "the Messaging token is reloaded from its file"
        );
    }
    let health_server = tokio::spawn(
        axum::serve(health, health_router(verifier, shutdown.clone(), reloader))
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .into_future(),
    );
    let mut router = Router::new()
        .route("/v1/socket", get(upgrade))
        .with_state(app);
    if let Some(attachments) = attachments {
        tracing::info!("serving attachments");
        router = router.merge(crate::attachments::router(attachments));
    }
    tracing::info!(addr = %listen_addr, "serving WebSockets");
    let http = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned());
    until_drained(http, shutdown.clone()).await?;

    // Upgraded connections outlive the HTTP server; each closes itself with 4005, a
    // hundred every 50 ms.
    sessions.close();
    if tokio::time::timeout(DRAIN_TIMEOUT, sessions.wait())
        .await
        .is_err()
    {
        tracing::warn!(open = sessions.len(), "connections still open after 10 s");
    }
    subscriber.await?;
    keys.await?;
    if let Some(reload_task) = reload_task {
        let _ = reload_task.await;
    }
    health_server.await??;
    tracing::info!("stopped");
    Ok(())
}

/// Runs the HTTP server `http` until it ends: by itself, or once it has finished the
/// requests it was serving when `shutdown` was cancelled (graceful shutdown). A request
/// still running [`DRAIN_TIMEOUT`] after shutdown (a stalled download or upload) is given
/// up, so it cannot hold the gateway up. Upgraded WebSockets are not its requests: they
/// drain on their own afterwards.
async fn until_drained<F>(http: F, shutdown: CancellationToken) -> std::io::Result<()>
where
    F: IntoFuture<Output = std::io::Result<()>>,
{
    let drained = async {
        shutdown.cancelled().await;
        tokio::time::sleep(DRAIN_TIMEOUT).await;
    };
    tokio::select! {
        served = http.into_future() => served,
        () = drained => {
            tracing::warn!("HTTP requests still running 10 s after shutdown were dropped");
            Ok(())
        }
    }
}

/// Keeps the token keys fresh: fetches them every 2 s until it has them, then every
/// 5 minutes (a token naming a new key fetches them at once, see [`Verifier`]). A failed
/// fetch keeps the keys it had.
async fn refresh_keys(verifier: Verifier, shutdown: CancellationToken) {
    loop {
        let fetched = tokio::select! {
            () = shutdown.cancelled() => return,
            fetched = verifier.fetch() => fetched,
        };
        let wait = match fetched {
            Ok(()) => KEYS_REFRESH,
            Err(error) => {
                tracing::warn!(%error, "could not fetch the token keys; retrying");
                if verifier.is_ready() {
                    KEYS_REFRESH / 10
                } else {
                    KEYS_RETRY
                }
            }
        };
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// `/healthz` always answers; `/readyz` answers once the token keys are loaded, until
/// shutdown begins. Readiness does not depend on Redis: without it devices still get
/// their entries, only later (after `Ready`, after acks and on retries), while an unready
/// gateway would refuse every client. The subscriber reconnects by itself, so liveness
/// does not depend on it either. With `PUSH_SECRET_RELOAD`, `/metrics` serves the secret
/// reload counters in the Prometheus text format 0.0.4; without, there is no `/metrics`.
fn health_router(
    verifier: Verifier,
    shutdown: CancellationToken,
    reloader: SecretReloader,
) -> Router {
    let router = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route(
            "/readyz",
            get(move || async move {
                if shutdown.is_cancelled() {
                    (StatusCode::SERVICE_UNAVAILABLE, "shutting down")
                } else if !verifier.is_ready() {
                    (StatusCode::SERVICE_UNAVAILABLE, "loading the token keys")
                } else {
                    (StatusCode::OK, "ready")
                }
            }),
        );
    if !reloader.enabled() {
        return router;
    }
    router.route(
        "/metrics",
        get(move || async move {
            (
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/plain; version=0.0.4; charset=utf-8",
                )],
                reloader.render_metrics(),
            )
        }),
    )
}

/// A message is at most [`MAX_FRAME_BYTES`]. A WebSocket frame may be bigger, up to
/// 512 KiB, so that a message over the limit is read whole and refused with a close frame
/// (1009) the client can read; a frame above 512 KiB is refused from its header, before
/// its payload is buffered, and the client may only see the connection drop.
const MAX_WEBSOCKET_FRAME: usize = 4 * MAX_FRAME_BYTES;

async fn upgrade(
    upgrade: WebSocketUpgrade,
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let ip = client_ip(&headers, app.config.client_ip_header.as_ref(), peer);
    let sessions = app.sessions.clone();
    upgrade
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_WEBSOCKET_FRAME)
        .on_upgrade(move |socket| sessions.track_future(connection(socket, app, ip)))
}

/// The client's IP: the last entry of the last line of the configured header, which the
/// proxy in front overwrites or appends to (`X-Real-IP` on ingress-nginx); else the peer.
fn client_ip(
    headers: &HeaderMap,
    header: Option<&axum::http::HeaderName>,
    peer: SocketAddr,
) -> IpAddr {
    header
        .and_then(|name| headers.get_all(name).iter().next_back())
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit(',').next())
        .and_then(|last| last.trim().parse().ok())
        .unwrap_or(peer.ip())
}

/// One client connection, from `Identify` to close.
async fn connection(mut socket: WebSocket, app: App, ip: IpAddr) {
    let mut session = Session::new(app.config.groups);
    let Some(admitted) = identify(&mut socket, &mut session, &app, ip).await else {
        return;
    };
    let Admitted {
        claims,
        mut membership,
        offer,
    } = admitted;
    membership.join_user(claims.user).await;
    let Some(mut ready) = session.identified(
        &claims,
        app.config.heartbeat,
        &offer.capabilities,
        offer.calls_active,
    ) else {
        return;
    };
    if let Body::Ready(ready) = &mut ready {
        ready.attachment_max_bytes = if offer
            .capabilities
            .contains(&push_proto::v1::Capability::Attachments)
        {
            app.config.attachment_max_bytes
        } else {
            0
        };
    }
    take_over(&app, claims.device, membership.connection()).await;
    let presence = presence::track(app.presence.clone(), claims.user, membership.connection());
    let mut connected = Connected {
        socket,
        session,
        messaging: app.messaging.clone(),
        verifier: app.verifier.clone(),
        limits: app.limits.clone(),
        ip,
        budget: FrameBudget::new(),
        user: claims.user,
        device: claims.device,
        expiry: Expiry::new(claims.expires_at),
        issued_at: claims.issued_at,
        retry: RetryDelay::default(),
        retry_at: None,
        activity: ActivityLimiter::new(Instant::now()),
        connection: membership.connection(),
        attached: false,
        attach_retry: RetryDelay::default(),
        attach_retry_at: None,
        attachments_active: offer.attachments_active,
    };
    let kicked = converse(&mut connected, &mut membership, &app, ready).await;
    // A newer connection of the device took over: it is live and keeps its own activity
    // fresh, which idle from this one would overwrite.
    if kicked != Some(KickReason::TakenOver) {
        connected.idle_on_close(&app);
    }
    // Also after a takeover: the registry only ever holds the device's newest connection
    // (an older connection's attach, even one landing after the newer one's, never replaces
    // it) and the detach only removes the entry if it names this connection, so the newer
    // connection stays registered whichever order the calls land in.
    connected.detach_on_close(&app);
    drop(presence);
}

/// Serves an identified connection, from `Ready` until it ends, whichever way. Returns the
/// kick that ended it, if one did.
async fn converse(
    connected: &mut Connected,
    membership: &mut Membership,
    app: &App,
    ready: Body,
) -> Option<KickReason> {
    if send(&mut connected.socket, ready).await.is_err() || connected.deliver().await.is_err() {
        return None;
    }
    if connected.session.calls_active() && connected.attach().await.is_err() {
        return None;
    }
    // Clients ping every heartbeat; one silent for two and a half is gone.
    let idle = app.config.heartbeat * 5 / 2;
    let mut idle_at = Instant::now() + idle;
    let mut sweep_at = Instant::now() + first_sweep(membership.connection());
    loop {
        let retry_at = connected.retry_at;
        let attach_retry_at = connected.attach_retry_at;
        let activity_due = connected.activity.next_due();
        let (warn_at, warned, deadline) = (
            connected.expiry.warn_at,
            connected.expiry.warned,
            connected.expiry.deadline,
        );
        tokio::select! {
            () = app.shutdown.cancelled() => {
                tokio::time::sleep(app.drain.next_delay()).await;
                close_with(&mut connected.socket, close::SHUTTING_DOWN, "server shutting down").await;
                return None;
            }
            () = tokio::time::sleep_until(idle_at) => {
                close_with(&mut connected.socket, close::POLICY_VIOLATION, "no frame within two and a half heartbeats").await;
                return None;
            }
            () = tokio::time::sleep_until(sweep_at) => {
                sweep_at = Instant::now() + SWEEP_INTERVAL;
                if connected.deliver().await.is_err() {
                    return None;
                }
            }
            signal = membership.next() => {
                let done = match signal {
                    Signal::Ring => connected.deliver().await,
                    Signal::Frame(frame) if connected.session.forwards(&frame) => {
                        let frame = connected.shown(*frame);
                        send(&mut connected.socket, frame).await
                    }
                    // A call frame for a connection that does not serve calls.
                    Signal::Frame(_) => Ok(()),
                    Signal::Kick(reason) => {
                        let (code, why) = kick_close(reason);
                        tracing::info!(device = %connected.device, ?reason, "connection kicked");
                        close_with(&mut connected.socket, code, why).await;
                        return Some(reason);
                    }
                };
                if done.is_err() {
                    return None;
                }
            }
            // The precondition disables the branch; the far-away instant is never awaited.
            () = tokio::time::sleep_until(retry_at.unwrap_or_else(far_future)), if retry_at.is_some() => {
                if connected.deliver().await.is_err() {
                    return None;
                }
            }
            // The kick branch returns as soon as a kick is observed, so no retry starts
            // after one; an attach still racing the takeover is refused by message-svc's
            // registry, which keeps the newer connection.
            () = tokio::time::sleep_until(attach_retry_at.unwrap_or_else(far_future)), if attach_retry_at.is_some() => {
                if connected.attach().await.is_err() {
                    return None;
                }
            }
            () = tokio::time::sleep_until(activity_due.unwrap_or_else(far_future)), if activity_due.is_some() => {
                if let Some(activity) = connected.activity.take_due(Instant::now()) {
                    if connected.publish_activity(activity).await.is_err() {
                        return None;
                    }
                }
            }
            () = tokio::time::sleep_until(warn_at), if !warned => {
                if connected.warn_expiry().await.is_err() {
                    return None;
                }
            }
            () = tokio::time::sleep_until(deadline) => {
                close_with(&mut connected.socket, close::REAUTH_REQUIRED, "the access token expired; send ReAuth in time").await;
                return None;
            }
            message = connected.socket.recv() => {
                idle_at = Instant::now() + idle;
                if matches!(message, Some(Ok(Message::Binary(_) | Message::Text(_))))
                    && !connected.budget.spend()
                {
                    tracing::info!(device = %connected.device, "too many frames");
                    close_with(&mut connected.socket, close::RATE_LIMITED, "too many frames; slow down").await;
                    return None;
                }
                let step = match message {
                    Some(Ok(Message::Binary(bytes))) => connected.session.on_binary(&bytes),
                    Some(Ok(Message::Text(_))) => connected.session.on_text(),
                    // WebSocket pings are answered by the library.
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Err(error)) => {
                        refuse_oversized(&mut connected.socket, error).await;
                        return None;
                    }
                    Some(Ok(Message::Close(_))) | None => return None,
                };
                if connected.run(step).await.is_err() {
                    return None;
                }
                membership.renewed(connected.issued_at);
            }
        }
    }
}

/// A message over the WebSocket limit ([`MAX_FRAME_BYTES`]) ends the connection with 1009
/// (RFC 6455: message too big); other read errors end it without a word, the peer being
/// gone or broken.
async fn refuse_oversized(socket: &mut WebSocket, error: axum::Error) {
    let oversized = error
        .into_inner()
        .downcast::<tokio_tungstenite::tungstenite::Error>()
        .is_ok_and(|error| matches!(*error, tokio_tungstenite::tungstenite::Error::Capacity(_)));
    if oversized {
        close_with(socket, close::MESSAGE_TOO_BIG, "a frame is at most 128 KiB").await;
    }
}

/// When a connection first sweeps: somewhere in the first five minutes, from its id, so
/// connections that came together do not sweep together.
fn first_sweep(connection_id: Uuid) -> Duration {
    let spread = u64::from(connection_id.as_bytes()[15]) * SWEEP_INTERVAL.as_secs() / 256;
    Duration::from_secs(spread.max(1))
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(24 * 60 * 60)
}

/// A connection message-svc admitted.
struct Admitted {
    claims: Claims,
    membership: Membership,
    offer: Offer,
}

/// What the server offers a connection, and which offers the client takes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Offer {
    /// `Ready.capabilities`.
    capabilities: Vec<Capability>,
    /// Calls are offered and the client advertised them.
    calls_active: bool,
    /// Attachments are offered and the client advertised them; otherwise every `Deliver`
    /// goes through the fallback ([`crate::fallback`]).
    attachments_active: bool,
}

/// What the server offers a connection: each feature the gateway has enabled
/// (`calls_enabled`, `attachments_enabled`) and message-svc offered; and which of them
/// are active, the client having `advertised` them too.
fn offer(
    calls_enabled: bool,
    attachments_enabled: bool,
    response: &IdentifyResponse,
    advertised: &[i32],
) -> Offer {
    let served = |enabled: bool, capability: Capability| {
        enabled && response.capabilities.contains(&i32::from(capability))
    };
    let mut capabilities = Vec::new();
    let mut active = |enabled: bool, capability: Capability| {
        if !served(enabled, capability) {
            return false;
        }
        capabilities.push(capability);
        advertised.contains(&i32::from(capability))
    };
    let calls_active = active(calls_enabled, Capability::Calls);
    let attachments_active = active(attachments_enabled, Capability::Attachments);
    Offer {
        capabilities,
        calls_active,
        attachments_active,
    }
}

/// Waits for the first frame, checks its token and asks message-svc whether the device it
/// names may connect. The connection watches the device's kicks before message-svc
/// answers, so a revocation or password reset committed after the answer still reaches
/// it. `None` once the connection is closed.
async fn identify(
    socket: &mut WebSocket,
    session: &mut Session,
    app: &App,
    ip: IpAddr,
) -> Option<Admitted> {
    let deadline = tokio::time::sleep(IDENTIFY_TIMEOUT);
    tokio::pin!(deadline);
    let step = loop {
        tokio::select! {
            () = &mut deadline => {
                close_with(socket, close::PROTOCOL_ERROR, "Identify must come within 5 s").await;
                return None;
            }
            () = app.shutdown.cancelled() => {
                close_with(socket, close::SHUTTING_DOWN, "server shutting down").await;
                return None;
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Binary(bytes))) => break session.on_binary(&bytes),
                Some(Ok(Message::Text(_))) => break session.on_text(),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Err(error)) => {
                    refuse_oversized(socket, error).await;
                    return None;
                }
                Some(Ok(Message::Close(_))) | None => return None,
            },
        }
    };
    let (token, advertised) = match step {
        Step::Identify {
            token,
            capabilities,
        } => (token, capabilities),
        Step::Close(code, reason) => {
            close_with(socket, code, reason).await;
            return None;
        }
        // Before Ready the session only asks to identify or to close.
        _ => {
            close_with(
                socket,
                close::PROTOCOL_ERROR,
                "the first frame must be Identify",
            )
            .await;
            return None;
        }
    };
    let claims = match verify(&app.verifier, &token).await {
        Ok(claims) => claims,
        Err(error) => {
            let (code, reason) = token_refusal(error);
            if error != TokenError::KeysUnavailable {
                tracing::warn!(
                    target: "security",
                    event = "gateway.identify.refused",
                    %ip,
                    close_code = code,
                    reason,
                    "a connection was refused"
                );
            }
            close_with(socket, code, reason).await;
            return None;
        }
    };
    let device = Subject {
        device: Some(claims.device),
        ..Subject::default()
    };
    // Fails open: devices keep connecting while Redis is down.
    if let Err(Refused::Limited { .. }) = app.limits.check(Action::Identify, device).await {
        tracing::warn!(
            target: "security",
            event = "gateway.rate_limited",
            %ip,
            user_id = %claims.user,
            device_id = %claims.device,
            "a device connects too often"
        );
        close_with(
            socket,
            close::RATE_LIMITED,
            "too many connections; back off",
        )
        .await;
        return None;
    }
    // Taken now, not when the socket opened: a connection that starts watching later is the
    // newer one, so its takeover wins even if it opened first and its token check stalled.
    let connection_id = Uuid::now_v7();
    let membership = app
        .hub
        .watch_device(claims.device, connection_id, claims.issued_at)
        .await;
    match admit(&mut app.messaging.clone(), &claims).await {
        Ok(response) => {
            let offer = offer(
                app.config.calls,
                app.config.attachments,
                &response,
                &advertised,
            );
            tracing::info!(
                user = %claims.user,
                device = %claims.device,
                calls_active = offer.calls_active,
                attachments_active = offer.attachments_active,
                "device connected"
            );
            Some(Admitted {
                claims,
                membership,
                offer,
            })
        }
        Err(refusal) => {
            let (code, reason) = refusal.close();
            if let Refusal::Close(code, reason) = refusal {
                if code != close::NOT_READY_YET {
                    tracing::warn!(
                        target: "security",
                        event = "gateway.identify.refused",
                        %ip,
                        user_id = %claims.user,
                        device_id = %claims.device,
                        close_code = code,
                        reason,
                        "a connection was refused"
                    );
                }
            }
            close_with(socket, code, reason).await;
            None
        }
    }
}

/// The claims of `token` if it passes and its 4002 deadline (`exp` + [`REAUTH_GRACE`]) is
/// still ahead. A token past the deadline but inside the leeway would be admitted only to
/// be closed with 4002 at once, so it is `Expired` here.
pub(crate) async fn verify(verifier: &Verifier, token: &str) -> Result<Claims, TokenError> {
    let claims = verifier.verify(token).await?;
    if unix_now() >= claims.expires_at + REAUTH_GRACE.as_secs() as i64 {
        return Err(TokenError::Expired);
    }
    Ok(claims)
}

/// The error for a request a rate limit refused: retryable either way, after the window
/// ends or once the counters answer again (fail closed).
fn limited(refused: Refused, request_id: u64) -> Error {
    let (code, message, retry_after_s) = match refused {
        Refused::Limited { retry_after_s } => (
            ErrorCode::RateLimited,
            "too many requests of this kind; retry later",
            retry_after_s,
        ),
        Refused::Unavailable => (
            ErrorCode::Unavailable,
            "the rate limits cannot be checked now; retry",
            1,
        ),
    };
    Error {
        code: code.into(),
        message: message.to_owned(),
        retryable: true,
        client_msg_id: None,
        request_id: Some(request_id),
        retry_after_s: Some(retry_after_s),
        action_id: None,
    }
}

/// Tells any other connection of the device, on any gateway, to close: the newest
/// connection wins (spec §7.3). Best effort: without Redis two connections may coexist
/// for a while, which the client tolerates.
async fn take_over(app: &App, device: Uuid, connection_id: Uuid) {
    let kick = Kick {
        reason: KickReason::TakenOver.into(),
        connection_id: id_bytes(connection_id),
        ..Kick::default()
    };
    let mut command = redis::cmd("PUBLISH");
    command.arg(kick_channel(device)).arg(kick.encode_to_vec());
    // Sent again once if the connection had been closed: a takeover kick closes only the
    // device's connections older than this one, so hearing it twice changes nothing.
    let command = &command;
    let publish = push_credentials::retry_if_dropped(|| async move {
        command.exec_async(&mut app.redis.clone()).await
    });
    tokio::select! {
        () = app.shutdown.cancelled() => {}
        published = tokio::time::timeout(REDIS_TIMEOUT, publish) => {
            if !matches!(published, Ok(Ok(()))) {
                tracing::warn!(%device, "could not announce the connection to other gateways");
            }
        }
    }
}

/// The close code and reason for a kick.
fn kick_close(reason: KickReason) -> (u16, &'static str) {
    match reason {
        KickReason::PasswordReset => (
            close::INVALID_IDENTITY,
            "the password was changed; sign in again",
        ),
        KickReason::DeviceRevoked => (close::DEVICE_REMOVED, "the device was revoked"),
        KickReason::TakenOver | KickReason::Unspecified => (
            close::OPENED_ELSEWHERE,
            "another connection of this device took over",
        ),
    }
}

/// The close code and reason for a token that did not pass.
fn token_refusal(error: TokenError) -> (u16, &'static str) {
    match error {
        TokenError::Invalid => (close::INVALID_IDENTITY, "the access token is not valid"),
        TokenError::Expired => (close::REAUTH_REQUIRED, "the access token has expired"),
        TokenError::KeysUnavailable => (
            close::INTERNAL_ERROR,
            "access tokens cannot be checked now; retry",
        ),
    }
}

/// Why message-svc did not admit a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// Close with this code and reason.
    Close(u16, &'static str),
    /// message-svc could not answer: retry later.
    Unavailable,
}

impl Refusal {
    fn close(self) -> (u16, &'static str) {
        match self {
            Self::Close(code, reason) => (code, reason),
            Self::Unavailable => (close::INTERNAL_ERROR, "the message service is unavailable"),
        }
    }
}

/// The close code and reason when message-svc refused a call because the connection's
/// device was revoked or its user's password changed: the session is over, even if the
/// kick that should have ended it was lost.
fn session_ended(status: &tonic::Status) -> Option<(u16, &'static str)> {
    match error_from_status(status).code() {
        ErrorCode::PasswordChanged => Some((
            close::INVALID_IDENTITY,
            "the password was changed; sign in again",
        )),
        ErrorCode::UnknownDevice => Some((close::DEVICE_REMOVED, "the device was revoked")),
        _ => None,
    }
}

/// Asks message-svc whether the device of a valid token may connect: it is active and the
/// user's, and the token is newer than the user's last password reset. Its answer lists
/// the features message-svc serves.
async fn admit(messaging: &mut MessagingApi, claims: &Claims) -> Result<IdentifyResponse, Refusal> {
    let request = IdentifyRequest {
        user_id: id_bytes(claims.user),
        device_id: id_bytes(claims.device),
        issued_at: claims.issued_at,
    };
    let status = match messaging.identify(request).await {
        Ok(response) => return Ok(response.into_inner()),
        Err(status) => status,
    };
    if let Some((code, reason)) = session_ended(&status) {
        return Err(Refusal::Close(code, reason));
    }
    match error_from_status(&status).code() {
        ErrorCode::DeviceNotReady => {
            // Normal for a second after a device registers: the worker has not relayed it.
            tracing::debug!(device = %claims.device, "device not relayed yet");
            Err(Refusal::Close(
                close::NOT_READY_YET,
                "the device is not ready yet; retry shortly",
            ))
        }
        _ => {
            tracing::warn!(code = ?status.code(), message = status.message(), "identify failed");
            Err(Refusal::Unavailable)
        }
    }
}

/// When the connection's token expires, and what to do about it.
#[derive(Debug, Clone, Copy)]
struct Expiry {
    /// The token's `exp`, in seconds since the Unix epoch.
    expires_at: i64,
    /// When to send `AuthExpiring`.
    warn_at: Instant,
    warned: bool,
    /// When to close with 4002 unless a `ReAuth` came.
    deadline: Instant,
}

impl Expiry {
    fn new(expires_at: i64) -> Self {
        let left = expires_at - unix_now();
        let at = |offset: i64| {
            Instant::now() + Duration::from_secs(u64::try_from(left + offset).unwrap_or(0))
        };
        Self {
            expires_at,
            warn_at: at(-(EXPIRY_WARNING.as_secs() as i64)),
            warned: false,
            deadline: at(REAUTH_GRACE.as_secs() as i64),
        }
    }

    /// Seconds until the token expires; 0 once it has.
    fn expires_in_s(&self) -> u32 {
        u32::try_from((self.expires_at - unix_now()).max(0)).unwrap_or(u32::MAX)
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// An identified connection.
struct Connected {
    socket: WebSocket,
    session: Session,
    messaging: MessagingApi,
    verifier: Verifier,
    limits: Limits,
    ip: IpAddr,
    budget: FrameBudget,
    user: Uuid,
    device: Uuid,
    expiry: Expiry,
    /// The `iat` of the current token: a password-reset kick spares a newer one.
    issued_at: i64,
    retry: RetryDelay,
    /// When to retry a failed sync; `None` while the last sync succeeded.
    retry_at: Option<Instant>,
    /// Paces the connection's activities and remembers the live ones.
    activity: ActivityLimiter,
    /// The connection's id: message-svc's call registry names it.
    connection: Uuid,
    /// Whether message-svc was asked to attach the connection (calls-active only), so it
    /// must be told when the connection closes.
    attached: bool,
    attach_retry: RetryDelay,
    /// When to retry a failed attach; `None` unless the last one failed.
    attach_retry_at: Option<Instant>,
    /// Whether the client takes attachments; otherwise entries go out through the
    /// fallback.
    attachments_active: bool,
}

impl Connected {
    /// `body` as this connection may see it: without attachments unless it takes them.
    fn shown(&self, mut body: Body) -> Body {
        if !self.attachments_active {
            match &mut body {
                Body::Deliver(deliver) => fallback::rewrite_deliver(deliver),
                Body::Response(response) => fallback::rewrite_response(response),
                _ => {}
            }
        }
        body
    }

    /// Does what the session asked for a client frame.
    async fn run(&mut self, step: Step) -> Result<(), Closed> {
        match step {
            Step::Reply(body) => send(&mut self.socket, body).await,
            Step::ReAuth(token) => self.reauth(&token).await,
            Step::Send(frame) => {
                let client_msg_id = frame.client_msg_id.clone();
                // Without the capability on this connection, message-svc may not serve
                // attachments either (an older replica during a rolling upgrade).
                if !self.attachments_active && !frame.attachments.is_empty() {
                    let error = Error {
                        code: ErrorCode::NotAvailable.into(),
                        message: "attachments are not available on this connection".to_owned(),
                        retryable: false,
                        client_msg_id: Some(client_msg_id),
                        request_id: None,
                        retry_after_s: None,
                        action_id: None,
                    };
                    return send(&mut self.socket, Body::Error(error)).await;
                }
                if !self.may_write(&client_msg_id).await? {
                    return Ok(());
                }
                let request = SendRequest {
                    user_id: id_bytes(self.user),
                    device_id: id_bytes(self.device),
                    send: Some(frame),
                };
                let body = match self.messaging.send(request).await {
                    Ok(ack) => Body::SendAck(ack.into_inner()),
                    Err(status) => {
                        self.end_if_over(&status).await?;
                        let mut error = error_from_status(&status);
                        error.client_msg_id = Some(client_msg_id);
                        Body::Error(error)
                    }
                };
                send(&mut self.socket, body).await
            }
            Step::Ack(ack) => {
                let request = AckRequest {
                    device_id: id_bytes(self.device),
                    ack: Some(ack),
                };
                match self.messaging.ack(request).await {
                    // An ack rings nobody: if the last sync left entries behind, this is
                    // the moment to fetch them.
                    Ok(response) if self.session.sync_after_ack(response.get_ref().moved) => {
                        self.deliver().await
                    }
                    Ok(_) => Ok(()),
                    Err(status) => {
                        self.end_if_over(&status).await?;
                        let error = Body::Error(error_from_status(&status));
                        send(&mut self.socket, error).await
                    }
                }
            }
            Step::Edit(edit) => {
                let client_msg_id = edit.client_msg_id.clone();
                if !self.may_write(&client_msg_id).await? {
                    return Ok(());
                }
                let request = EditRequest {
                    user_id: id_bytes(self.user),
                    device_id: id_bytes(self.device),
                    edit: Some(edit),
                };
                let answer = self.messaging.edit(request).await;
                self.acknowledge(answer, client_msg_id).await
            }
            Step::Delete(delete) => {
                let client_msg_id = delete.client_msg_id.clone();
                if !self.may_write(&client_msg_id).await? {
                    return Ok(());
                }
                let request = DeleteRequest {
                    user_id: id_bytes(self.user),
                    device_id: id_bytes(self.device),
                    delete: Some(delete),
                };
                let answer = self.messaging.delete(request).await;
                self.acknowledge(answer, client_msg_id).await
            }
            Step::ReadUpTo(read) => {
                let request = ReadUpToRequest {
                    user_id: id_bytes(self.user),
                    read: Some(read),
                };
                match self.messaging.read_up_to(request).await {
                    Ok(_) => Ok(()),
                    Err(status) => {
                        self.end_if_over(&status).await?;
                        let error = Body::Error(error_from_status(&status));
                        send(&mut self.socket, error).await
                    }
                }
            }
            Step::Request(request) => {
                let request_id = request.request_id;
                if let Some(action) = request.body.as_ref().and_then(Action::of) {
                    let who = Subject {
                        ip: Some(self.ip),
                        user: Some(self.user),
                        device: None,
                    };
                    if let Err(refused) = self.limits.check(action, who).await {
                        let error = limited(refused, request_id);
                        return send(&mut self.socket, Body::Error(error)).await;
                    }
                }
                let call = RequestCall {
                    user_id: id_bytes(self.user),
                    request: Some(request),
                };
                let body = match self.messaging.request(call).await {
                    Ok(response) => self.shown(Body::Response(response.into_inner())),
                    Err(status) => {
                        self.end_if_over(&status).await?;
                        let mut error = error_from_status(&status);
                        error.request_id = Some(request_id);
                        Body::Error(error)
                    }
                };
                send(&mut self.socket, body).await
            }
            Step::Activity(activity) => match self.activity.offer(activity, Instant::now()) {
                Some(activity) => self.publish_activity(activity).await,
                None => Ok(()),
            },
            Step::Close(code, reason) => {
                close_with(&mut self.socket, code, reason).await;
                Err(Closed)
            }
            Step::Identify { .. } => {
                let error = error_frame(ErrorCode::BadFrame, "already identified");
                send(&mut self.socket, error).await
            }
            Step::Call(frame) => self.call(frame).await,
        }
    }

    /// Forwards a call frame to message-svc. A `CallInvite` is counted against the user's
    /// attempts first (fails closed). Refusals are answered with `CallError` naming the
    /// frame's call; an invite that cannot ring is answered with its `CallEnded`. The
    /// frame and its fields (SDP, candidates) are never logged.
    async fn call(&mut self, frame: CallFrame) -> Result<(), Closed> {
        let call_id = frame.call_id().to_vec();
        if matches!(frame, CallFrame::Invite(_)) {
            let who = Subject {
                user: Some(self.user),
                ..Subject::default()
            };
            if let Err(refused) = self.limits.check(Action::CallInvite, who).await {
                let (code, message, retry_after_s) = match refused {
                    Refused::Limited { retry_after_s } => {
                        tracing::warn!(
                            target: "security",
                            event = "gateway.call.rate_limited",
                            user_id = %self.user,
                            device_id = %self.device,
                            "a user calls too often"
                        );
                        (
                            ErrorCode::RateLimited,
                            "too many calls; retry later",
                            retry_after_s,
                        )
                    }
                    Refused::Unavailable => (
                        ErrorCode::Unavailable,
                        "calls cannot be placed now; retry",
                        1,
                    ),
                };
                let error = CallError {
                    call_id,
                    code: code.into(),
                    message: message.to_owned(),
                    retryable: true,
                    retry_after_s: Some(retry_after_s),
                    action_id: None,
                };
                return send(&mut self.socket, Body::CallError(error)).await;
            }
        }
        let request = CallRequest {
            user_id: id_bytes(self.user),
            device_id: id_bytes(self.device),
            frame: Some(frame.into()),
        };
        let body = match self.messaging.call(request).await {
            Ok(reply) => match reply.into_inner().ended {
                Some(ended) => Body::CallEnded(ended),
                None => return Ok(()),
            },
            Err(status) => {
                self.end_if_over(&status).await?;
                Body::CallError(call_error(call_id, &status))
            }
        };
        send(&mut self.socket, body).await
    }

    /// The connection's entry in message-svc's call registry.
    fn call_device(&self) -> CallDeviceRequest {
        CallDeviceRequest {
            user_id: id_bytes(self.user),
            device_id: id_bytes(self.device),
            connection_id: id_bytes(self.connection),
        }
    }

    /// Attaches a calls-active connection to message-svc's call registry and sends the
    /// device's `CallSync`. A failed attach is retried after [`RetryDelay`], from the
    /// connection's loop.
    async fn attach(&mut self) -> Result<(), Closed> {
        // Detaching is idempotent: the connection detaches when it closes even if this
        // attempt's answer is lost.
        self.attached = true;
        match self.messaging.call_attach(self.call_device()).await {
            Ok(sync) => {
                self.attach_retry.succeeded();
                self.attach_retry_at = None;
                send(&mut self.socket, Body::CallSync(sync.into_inner())).await
            }
            Err(status) => {
                self.end_if_over(&status).await?;
                let delay = self.attach_retry.failed();
                self.attach_retry_at = Some(Instant::now() + delay);
                tracing::warn!(
                    device = %self.device,
                    code = ?status.code(),
                    retry_in = ?delay,
                    "call attach failed"
                );
                Ok(())
            }
        }
    }

    /// The connection ended: if it was attached for calls, tells message-svc (the call's
    /// grace starts). In a task of its own, which shutdown waits for.
    fn detach_on_close(&self, app: &App) {
        if !(self.session.calls_active() && self.attached) {
            return;
        }
        let request = self.call_device();
        let mut messaging = self.messaging.clone();
        let device = self.device;
        app.sessions.spawn(async move {
            let call = messaging.call_detach(request);
            if !matches!(tokio::time::timeout(DETACH_TIMEOUT, call).await, Ok(Ok(_))) {
                tracing::warn!(%device, "could not detach a closed connection from calls");
            }
        });
    }

    /// Counts a write (`Send`, `Edit`, `Delete`) against the user's quota. Over it, the
    /// client gets a retryable `RATE_LIMITED` for that `client_msg_id` and `false`. Fails
    /// open: without Redis, writes go on.
    async fn may_write(&mut self, client_msg_id: &[u8]) -> Result<bool, Closed> {
        let who = Subject {
            user: Some(self.user),
            ..Subject::default()
        };
        let Err(Refused::Limited { retry_after_s }) = self.limits.check(Action::Write, who).await
        else {
            return Ok(true);
        };
        tracing::warn!(
            target: "security",
            event = "gateway.write.rate_limited",
            ip = %self.ip,
            user_id = %self.user,
            device_id = %self.device,
            "a user writes too often"
        );
        let error = Error {
            code: ErrorCode::RateLimited.into(),
            message: "too many messages; retry later".to_owned(),
            retryable: true,
            client_msg_id: Some(client_msg_id.to_vec()),
            request_id: None,
            retry_after_s: Some(retry_after_s),
            action_id: None,
        };
        send(&mut self.socket, Body::Error(error)).await?;
        Ok(false)
    }

    /// Answers an edit or a delete: its `SendAck`, or the error with its `client_msg_id`.
    async fn acknowledge(
        &mut self,
        answer: Result<tonic::Response<SendAck>, tonic::Status>,
        client_msg_id: Vec<u8>,
    ) -> Result<(), Closed> {
        let body = match answer {
            Ok(ack) => Body::SendAck(ack.into_inner()),
            Err(status) => {
                self.end_if_over(&status).await?;
                let mut error = error_from_status(&status);
                error.client_msg_id = Some(client_msg_id);
                Body::Error(error)
            }
        };
        send(&mut self.socket, body).await
    }

    /// Closes the connection when message-svc refused a call because the session is over
    /// ([`session_ended`]); otherwise lets the caller answer the error.
    async fn end_if_over(&mut self, status: &tonic::Status) -> Result<(), Closed> {
        match session_ended(status) {
            Some((code, reason)) => {
                close_with(&mut self.socket, code, reason).await;
                Err(Closed)
            }
            None => Ok(()),
        }
    }

    /// Hands an activity the limiter let through to message-svc, which fans it out. A
    /// refusal is answered with an error without ids that is never retryable: SDKs read
    /// an anonymous retryable error as "send ReAuth again", and activity is refreshed
    /// anyway.
    async fn publish_activity(&mut self, activity: Activity) -> Result<(), Closed> {
        let request = ActivityRequest {
            user_id: id_bytes(self.user),
            device_id: id_bytes(self.device),
            activity: Some(activity.clone()),
        };
        match self.messaging.activity(request).await {
            Ok(_) => {
                self.activity.sent(&activity, Instant::now());
                Ok(())
            }
            Err(status) => {
                self.end_if_over(&status).await?;
                let mut error = error_from_status(&status);
                error.retryable = false;
                error.retry_after_s = None;
                send(&mut self.socket, Body::Error(error)).await
            }
        }
    }

    /// The connection ended: tells the other members of every conversation where its
    /// last activity still lasts that it went idle. In tasks of their own, which shutdown
    /// waits for, so a closing connection does not wait on message-svc.
    fn idle_on_close(&self, app: &App) {
        for conversation in self.activity.still_live(Instant::now()) {
            let request = ActivityRequest {
                user_id: id_bytes(self.user),
                device_id: id_bytes(self.device),
                activity: Some(Activity {
                    conversation_id: conversation,
                    state: ActivityState::Idle.into(),
                    label: None,
                }),
            };
            let mut messaging = self.messaging.clone();
            let device = self.device;
            app.sessions.spawn(async move {
                let call = messaging.activity(request);
                if !matches!(
                    tokio::time::timeout(IDLE_ON_CLOSE_TIMEOUT, call).await,
                    Ok(Ok(_))
                ) {
                    tracing::warn!(%device, "could not announce idle for a closed connection");
                }
            });
        }
    }

    /// Tells the client its token expires soon, once per token.
    async fn warn_expiry(&mut self) -> Result<(), Closed> {
        self.expiry.warned = true;
        let warning = AuthExpiring {
            expires_in_s: self.expiry.expires_in_s(),
        };
        send(&mut self.socket, Body::AuthExpiring(warning)).await
    }

    /// A fresh token for the connection: it must pass, name the same user and device, and
    /// be newer than the user's last password reset. Nothing answers a good one. When the
    /// keys or message-svc cannot be reached, a retryable error asks the client to send it
    /// again; the 4002 deadline still applies.
    async fn reauth(&mut self, token: &str) -> Result<(), Closed> {
        let claims = match verify(&self.verifier, token).await {
            Ok(claims) => claims,
            Err(TokenError::KeysUnavailable) => return self.retry_reauth().await,
            Err(error) => {
                let (code, reason) = token_refusal(error);
                close_with(&mut self.socket, code, reason).await;
                return Err(Closed);
            }
        };
        if claims.user != self.user || claims.device != self.device {
            tracing::warn!(
                target: "security",
                event = "gateway.reauth.mismatch",
                ip = %self.ip,
                user_id = %self.user,
                device_id = %self.device,
                "a ReAuth token named another device"
            );
            close_with(
                &mut self.socket,
                close::INVALID_IDENTITY,
                "the token names another device",
            )
            .await;
            return Err(Closed);
        }
        // The connection's capabilities were settled at Identify.
        match admit(&mut self.messaging, &claims).await {
            Ok(_) => {
                self.expiry = Expiry::new(claims.expires_at);
                self.issued_at = claims.issued_at;
                Ok(())
            }
            Err(Refusal::Unavailable) => self.retry_reauth().await,
            Err(Refusal::Close(code, reason)) => {
                close_with(&mut self.socket, code, reason).await;
                Err(Closed)
            }
        }
    }

    async fn retry_reauth(&mut self) -> Result<(), Closed> {
        let error = Error {
            code: ErrorCode::Unavailable.into(),
            message: "the token could not be checked now; send ReAuth again".to_owned(),
            retryable: true,
            client_msg_id: None,
            request_id: None,
            retry_after_s: Some(1),
            action_id: None,
        };
        send(&mut self.socket, Body::Error(error)).await
    }

    /// Pushes every entry the device has not been sent yet. A failed sync is retried
    /// after [`RetryDelay`], from the connection's loop.
    async fn deliver(&mut self) -> Result<(), Closed> {
        loop {
            let request = SyncRequest {
                device_id: id_bytes(self.device),
                limit: 0,
            };
            let batch = match self.messaging.sync(request).await {
                Ok(batch) => batch.into_inner(),
                Err(status) => {
                    self.end_if_over(&status).await?;
                    let delay = self.retry.failed();
                    self.retry_at = Some(Instant::now() + delay);
                    tracing::warn!(
                        code = ?status.code(),
                        message = status.message(),
                        retry_in = ?delay,
                        "sync failed"
                    );
                    return Ok(());
                }
            };
            self.retry.succeeded();
            self.retry_at = None;
            self.session.synced(batch.more);
            let fresh = self.session.fresh(batch.entries);
            let progressed = !fresh.is_empty();
            for entry in fresh {
                let entry = self.shown(Body::Deliver(entry));
                send(&mut self.socket, entry).await?;
            }
            // Without acks a repeated sync returns the same batch: stop here. The ack that
            // moves the position syncs again (`Session::sync_after_ack`).
            if !(batch.more && progressed) {
                return Ok(());
            }
        }
    }
}

/// The `CallError` for a call frame message-svc refused. A message-svc from before calls
/// (`UNIMPLEMENTED`, during a rollout) or one that cannot be reached is `UNAVAILABLE`,
/// retryable.
fn call_error(call_id: Vec<u8>, status: &tonic::Status) -> CallError {
    let error = if status.code() == tonic::Code::Unimplemented {
        Error {
            code: ErrorCode::Unavailable.into(),
            message: "calls are not available now; retry".to_owned(),
            retryable: true,
            client_msg_id: None,
            request_id: None,
            retry_after_s: Some(1),
            action_id: None,
        }
    } else {
        error_from_status(status)
    };
    CallError {
        call_id,
        code: error.code,
        message: error.message,
        retryable: error.retryable,
        retry_after_s: error.retry_after_s,
        action_id: error.action_id,
    }
}

/// Sends one frame. A client that does not take it within 10 s is cut off.
async fn send(socket: &mut WebSocket, body: Body) -> Result<(), Closed> {
    let message = Message::Binary(encode_frame(body).into());
    match tokio::time::timeout(WRITE_TIMEOUT, socket.send(message)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(Closed),
    }
}

/// Closes the connection (RFC 6455 §7.1.2): sends the close frame, then reads until the
/// client answers it, so the client receives the frame before the connection is dropped;
/// dropping it first can reset the connection and lose the frame. Both together take at
/// most [`CLOSE_TIMEOUT`].
async fn close_with(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    let handshake = async {
        if socket.send(Message::Close(Some(frame))).await.is_err() {
            return;
        }
        while let Some(Ok(message)) = socket.recv().await {
            if matches!(message, Message::Close(_)) {
                return;
            }
        }
    };
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, handshake).await;
}

/// Structured JSON logs on stdout. The level comes from `RUST_LOG` (default `info`),
/// through [`log_filter`].
pub fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(log_filter(filter))
        .with_current_span(false)
        .init();
}

/// `filter` with the WebSocket library capped at `debug`, whatever it asks for: at
/// `trace` tungstenite logs every frame with its payload (access tokens, messages, call
/// SDP and ICE candidates).
pub fn log_filter(filter: tracing_subscriber::EnvFilter) -> tracing_subscriber::EnvFilter {
    filter.add_directive(
        "tungstenite=debug"
            .parse()
            .expect("a valid filter directive"),
    )
}

/// Resolves on Ctrl-C, or on SIGTERM where there is one (Kubernetes sends it).
pub async fn terminated() {
    let interrupt = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                terminate.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderName, HeaderValue};

    use super::*;

    const PEER: &str = "192.0.2.1:4000";

    #[tokio::test(start_paused = true)]
    async fn a_stalled_http_server_is_given_up_the_drain_after_shutdown() {
        let shutdown = CancellationToken::new();
        let stalled = std::future::pending::<std::io::Result<()>>();
        let mut serving = std::pin::pin!(until_drained(stalled, shutdown.clone()));
        assert!(
            tokio::time::timeout(Duration::from_secs(60), &mut serving)
                .await
                .is_err(),
            "it serves until shutdown"
        );
        shutdown.cancel();
        let cancelled = tokio::time::Instant::now();
        serving.await.unwrap();
        assert_eq!(cancelled.elapsed(), DRAIN_TIMEOUT);
    }

    #[tokio::test]
    async fn a_server_that_ends_by_itself_ends_with_its_result() {
        let failed = async { Err(std::io::Error::other("bind")) };
        assert!(
            until_drained(failed, CancellationToken::new())
                .await
                .is_err()
        );
    }

    fn peer() -> SocketAddr {
        PEER.parse().unwrap()
    }

    fn headers(name: &str, lines: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(line).unwrap(),
            );
        }
        headers
    }

    fn forwarded() -> HeaderName {
        HeaderName::from_static("x-forwarded-for")
    }

    #[test]
    fn calls_are_offered_only_when_both_services_serve_them_and_active_when_advertised() {
        let calls = i32::from(Capability::Calls);
        let serving = IdentifyResponse {
            capabilities: vec![calls],
        };
        let old = IdentifyResponse::default();
        let offered = |enabled, response: &IdentifyResponse, advertised: &[i32]| {
            let offer = offer(enabled, false, response, advertised);
            (offer.capabilities, offer.calls_active)
        };
        assert_eq!(
            offered(true, &serving, &[calls]),
            (vec![Capability::Calls], true)
        );
        assert_eq!(
            offered(true, &serving, &[]),
            (vec![Capability::Calls], false)
        );
        assert_eq!(offered(false, &serving, &[calls]), (Vec::new(), false));
        assert_eq!(offered(true, &old, &[calls]), (Vec::new(), false));
    }

    #[test]
    fn attachments_are_offered_when_both_services_serve_them_and_active_when_advertised() {
        let (calls, images) = (
            i32::from(Capability::Calls),
            i32::from(Capability::Attachments),
        );
        let serving = IdentifyResponse {
            capabilities: vec![calls, images],
        };
        let both = offer(true, true, &serving, &[calls, images]);
        assert_eq!(
            both.capabilities,
            vec![Capability::Calls, Capability::Attachments]
        );
        assert!(both.calls_active && both.attachments_active);
        let old_client = offer(false, true, &serving, &[]);
        assert_eq!(old_client.capabilities, vec![Capability::Attachments]);
        assert!(!old_client.attachments_active);
        let gateway_off = offer(false, false, &serving, &[images]);
        assert!(gateway_off.capabilities.is_empty() && !gateway_off.attachments_active);
        let svc_off = offer(true, true, &IdentifyResponse::default(), &[images]);
        assert!(svc_off.capabilities.is_empty() && !svc_off.attachments_active);
    }

    #[test]
    fn an_old_message_svc_makes_call_errors_retryable() {
        let call_id = id_bytes(Uuid::now_v7());
        let error = call_error(call_id.clone(), &tonic::Status::unimplemented("no Call"));
        assert_eq!(error.call_id, call_id);
        assert_eq!(error.code(), ErrorCode::Unavailable);
        assert!(error.retryable);
    }

    #[test]
    fn the_last_entry_of_forwarded_for_is_used() {
        let headers = headers("x-forwarded-for", &["203.0.113.9, 198.51.100.7,  10.1.1.1"]);
        assert_eq!(
            client_ip(&headers, Some(&forwarded()), peer()),
            "10.1.1.1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn the_last_line_wins_over_earlier_lines() {
        let headers = headers(
            "x-forwarded-for",
            &["203.0.113.9, 198.51.100.7", "10.1.1.1, 10.2.2.2"],
        );
        assert_eq!(
            client_ip(&headers, Some(&forwarded()), peer()),
            "10.2.2.2".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn an_invalid_value_falls_back_to_the_peer() {
        let headers = headers("x-forwarded-for", &["203.0.113.9, not-an-ip"]);
        assert_eq!(client_ip(&headers, Some(&forwarded()), peer()), peer().ip());
    }

    #[test]
    fn a_missing_header_or_no_configured_header_falls_back_to_the_peer() {
        assert_eq!(
            client_ip(&HeaderMap::new(), Some(&forwarded()), peer()),
            peer().ip()
        );
        let headers = headers("x-forwarded-for", &["10.1.1.1"]);
        assert_eq!(client_ip(&headers, None, peer()), peer().ip());
    }

    #[test]
    fn an_ipv6_address_is_accepted() {
        let headers = headers("x-forwarded-for", &["203.0.113.9, 2001:db8::1"]);
        assert_eq!(
            client_ip(&headers, Some(&forwarded()), peer()),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn x_real_ip_works_when_configured() {
        let headers = headers("x-real-ip", &["198.51.100.20"]);
        let name = HeaderName::from_static("x-real-ip");
        assert_eq!(
            client_ip(&headers, Some(&name), peer()),
            "198.51.100.20".parse::<IpAddr>().unwrap()
        );
        assert_eq!(client_ip(&headers, Some(&forwarded()), peer()), peer().ip());
    }
}
