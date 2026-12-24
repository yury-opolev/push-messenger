//! The gateway over real WebSockets, in front of message-svc's API (on the in-memory
//! store) and a real Redis (Docker must be running).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use push_auth_core::tokens::AccessTokens;
use push_domain::{
    ConversationId, DeviceId, InMemoryStore, MAX_SYNC_BATCH, Messaging, SystemClock, UserId,
};
use push_gateway::{Config, serve};
use push_message_svc::{InternalToken, MessagingApi, RedisNotifier};
use push_proto::internal::v1::messaging_client::MessagingClient;
use push_proto::internal::v1::messaging_server::{self, MessagingServer};
use push_proto::internal::v1::{
    AckRequest, AckResponse, ActivityRequest, ActivityResponse, AnnouncePresenceRequest,
    AnnouncePresenceResponse, CallDetachResponse, CallDeviceRequest, CallReply, CallRequest,
    DeleteRequest, EditRequest, IdentifyRequest, IdentifyResponse, ReadUpToRequest,
    ReadUpToResponse, RequestCall, SendRequest, SyncRequest, SyncResponse,
};
use push_proto::v1;
use push_proto::v1::frame::Body;
use push_proto::v1::{
    Ack, AuthExpiring, Capability, Contact, ContactAccept, ContactEvent, ContactRequest,
    ContactState, ContentType, CreateGroup, Delete, DirectReceipt, Edit, ErrorCode, Identify,
    ListContacts, ListConversations, OpenDirect, Ping, Pong, ReAuth, ReadPosition, ReadUpTo,
    Receipt, RedeemInvite, Send, SendAck, SetReaction, delete, edit, receipt, request, response,
};
use push_proto::{MAX_FRAME_BYTES, decode_frame, encode_frame, id, id_bytes};
use testcontainers_modules::redis::Redis;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tokio_util::sync::CancellationToken;
use tonic::service::Interceptor;
use tonic::{Request, Response, Status};
use uuid::Uuid;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Api = MessagingApi<InMemoryStore, SystemClock, RedisNotifier>;

/// message-svc's `Messaging` service, whose first `sync_failures` syncs fail as if the
/// service were restarting.
struct FlakySync {
    api: Api,
    sync_failures: Mutex<u32>,
}

#[tonic::async_trait]
impl messaging_server::Messaging for FlakySync {
    async fn identify(
        &self,
        request: Request<IdentifyRequest>,
    ) -> Result<Response<IdentifyResponse>, Status> {
        self.api.identify(request).await
    }

    async fn send(&self, request: Request<SendRequest>) -> Result<Response<SendAck>, Status> {
        self.api.send(request).await
    }

    async fn sync(&self, request: Request<SyncRequest>) -> Result<Response<SyncResponse>, Status> {
        let failing = {
            let mut left = self.sync_failures.lock().unwrap();
            let failing = *left > 0;
            *left = left.saturating_sub(1);
            failing
        };
        if failing {
            return Err(Status::unavailable("message-svc is restarting"));
        }
        self.api.sync(request).await
    }

    async fn ack(&self, request: Request<AckRequest>) -> Result<Response<AckResponse>, Status> {
        self.api.ack(request).await
    }

    async fn edit(&self, request: Request<EditRequest>) -> Result<Response<SendAck>, Status> {
        self.api.edit(request).await
    }

    async fn delete(&self, request: Request<DeleteRequest>) -> Result<Response<SendAck>, Status> {
        self.api.delete(request).await
    }

    async fn read_up_to(
        &self,
        request: Request<ReadUpToRequest>,
    ) -> Result<Response<ReadUpToResponse>, Status> {
        self.api.read_up_to(request).await
    }

    async fn request(
        &self,
        request: Request<RequestCall>,
    ) -> Result<Response<push_proto::v1::Response>, Status> {
        self.api.request(request).await
    }

    async fn activity(
        &self,
        request: Request<ActivityRequest>,
    ) -> Result<Response<ActivityResponse>, Status> {
        self.api.activity(request).await
    }

    async fn announce_presence(
        &self,
        request: Request<AnnouncePresenceRequest>,
    ) -> Result<Response<AnnouncePresenceResponse>, Status> {
        self.api.announce_presence(request).await
    }

    async fn call(&self, request: Request<CallRequest>) -> Result<Response<CallReply>, Status> {
        self.api.call(request).await
    }

    async fn call_attach(
        &self,
        request: Request<CallDeviceRequest>,
    ) -> Result<Response<v1::CallSync>, Status> {
        self.api.call_attach(request).await
    }

    async fn call_detach(
        &self,
        request: Request<CallDeviceRequest>,
    ) -> Result<Response<CallDetachResponse>, Status> {
        self.api.call_detach(request).await
    }
}

struct Stack {
    _redis: ContainerAsync<Redis>,
    /// message-svc's domain, to set up users, contacts and conversations directly.
    messaging: Arc<Messaging<InMemoryStore, SystemClock, RedisNotifier>>,
    message_svc: String,
    /// auth-svc's token issuer, whose key set the gateway fetches.
    issuer: AccessTokens,
    gateway: SocketAddr,
    /// The gateway's health listener.
    health: SocketAddr,
    /// The `authorization` of the last call message-svc received.
    presented: Arc<Mutex<Option<String>>>,
    shutdown: CancellationToken,
    server: JoinHandle<anyhow::Result<()>>,
}

/// The URL the gateway names itself by: the audience of its tokens.
const AUDIENCE: &str = "ws://push.test/v1/socket";
/// The gateway's token for message-svc's `Messaging` API.
const MESSAGING_TOKEN: &str = "messaging-token-for-the-gateway-tests";
/// The token that replaces [`MESSAGING_TOKEN`] in the rotation test.
const ROTATED_TOKEN: &str = "messaging-token-rotated-for-the-gateway-tests";
/// How long a closed connection keeps its presence lease: short, so tests see offline.
const PRESENCE_GRACE: Duration = Duration::from_millis(300);

/// Redis, message-svc's API on the in-memory store, auth-svc's key set, and the gateway,
/// on free ports.
async fn stack() -> Stack {
    stack_with(0, Duration::from_secs(30)).await
}

/// As [`stack`], with message-svc failing its first `sync_failures` syncs, and the
/// gateway announcing `heartbeat`.
async fn stack_with(sync_failures: u32, heartbeat: Duration) -> Stack {
    stack_from(sync_failures, heartbeat, None).await
}

/// As [`stack_with`]; with `reload`, the gateway reads its token from that file and
/// reloads it every second, and message-svc also accepts [`ROTATED_TOKEN`].
async fn stack_from(
    sync_failures: u32,
    heartbeat: Duration,
    reload: Option<std::path::PathBuf>,
) -> Stack {
    let redis = Redis::default()
        .with_tag("7-alpine")
        .start()
        .await
        .expect("start Redis (is Docker running?)");
    let redis_url = format!(
        "redis://127.0.0.1:{}",
        redis.get_host_port_ipv4(6379).await.unwrap()
    );

    let notifier = RedisNotifier::connect(&redis_url).await.unwrap();
    let presence = Arc::new(notifier.presence());
    let messaging = Arc::new(Messaging::new(
        InMemoryStore::default(),
        SystemClock,
        notifier,
    ));
    let grpc = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let message_svc = format!("http://{}", grpc.local_addr().unwrap());
    let presented = Arc::new(Mutex::new(None));
    let mut guard = InternalToken::messaging(Some(MESSAGING_TOKEN.to_owned()));
    if reload.is_some() {
        guard = guard.with_secondary(Some(ROTATED_TOKEN.to_owned()));
    }
    let record = Arc::clone(&presented);
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(MessagingServer::with_interceptor(
                FlakySync {
                    api: MessagingApi::with_presence(Arc::clone(&messaging), presence),
                    sync_failures: Mutex::new(sync_failures),
                },
                move |request: Request<()>| {
                    *record.lock().unwrap() = request
                        .metadata()
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    guard.call(request)
                },
            ))
            .serve_with_incoming(TcpListenerStream::new(grpc)),
    );

    // auth-svc's key set, as `GET /v1/auth/jwks` serves it.
    let issuer = AccessTokens::from_seed(&[7; 32], AUDIENCE).unwrap();
    let jwks = issuer.jwks();
    let keys = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let auth_url = format!("http://{}", keys.local_addr().unwrap());
    let routes = axum::Router::new().route(
        "/v1/auth/jwks",
        axum::routing::get(move || async move { axum::Json(jwks) }),
    );
    tokio::spawn(axum::serve(keys, routes).into_future());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let health = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = listener.local_addr().unwrap();
    let config = Config {
        message_svc_url: message_svc.clone(),
        messaging_token: MESSAGING_TOKEN.to_owned(),
        redis: push_credentials::RedisTarget::Password { url: redis_url },
        azure: None,
        auth_url,
        token_audience: AUDIENCE.to_owned(),
        listen_addr: gateway,
        health_addr: health.local_addr().unwrap(),
        heartbeat,
        groups: false,
        client_ip_header: None,
        presence_grace: PRESENCE_GRACE,
        calls: false,
        call_attempts_per_hour: 30,
        attachments: false,
        attachment_max_bytes: 10 * 1024 * 1024,
        attachment_max_concurrent_requests: 64,
        reload: reload.map(|path| push_credentials::ReloadSettings {
            interval: Duration::from_secs(1),
            files: [("PUSH_MESSAGING_TOKEN", path)].into_iter().collect(),
        }),
    };
    let health_addr = config.health_addr;
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(serve(config, listener, health, shutdown.clone()));
    Stack {
        _redis: redis,
        messaging,
        message_svc,
        issuer,
        gateway,
        health: health_addr,
        presented,
        shutdown,
        server,
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// A user with one device, relayed to message-svc as the worker relays them.
async fn person(stack: &Stack) -> (Uuid, Uuid) {
    let (user, device) = (Uuid::now_v7(), Uuid::now_v7());
    stack
        .messaging
        .device_registered(DeviceId(device), UserId(user))
        .await
        .unwrap();
    (user, device)
}

/// Makes two users contacts and opens their direct conversation.
async fn direct_chat(stack: &Stack, alice: Uuid, bob: Uuid) -> Vec<u8> {
    let (alice, bob) = (UserId(alice), UserId(bob));
    stack.messaging.contact_request(alice, bob).await.unwrap();
    stack.messaging.contact_accept(bob, alice).await.unwrap();
    let conversation = stack.messaging.open_direct(alice, bob).await.unwrap();
    id_bytes(conversation.0)
}

async fn connect(stack: &Stack) -> Socket {
    let (socket, _) = connect_async(format!("ws://{}/v1/socket", stack.gateway))
        .await
        .expect("connect to the gateway");
    socket
}

async fn send(socket: &mut Socket, body: Body) {
    socket
        .send(Message::Binary(encode_frame(body).into()))
        .await
        .unwrap();
}

/// An `Identify` with an access token issued now.
fn identify(stack: &Stack, user: Uuid, device: Uuid) -> Body {
    identify_issued(stack, user, device, now())
}

/// An `Identify` with an access token issued at `issued_at` (seconds); it expires 15
/// minutes later.
fn identify_issued(stack: &Stack, user: Uuid, device: Uuid, issued_at: i64) -> Body {
    let (token, _) = stack.issuer.issue(user, device, issued_at);
    Body::Identify(Identify {
        token,
        capabilities: Vec::new(),
    })
}

/// Connects and identifies with a token issued now; returns once `Ready` arrived.
async fn ready(stack: &Stack, user: Uuid, device: Uuid) -> Socket {
    let mut socket = connect(stack).await;
    send(&mut socket, identify(stack, user, device)).await;
    assert!(matches!(next(&mut socket).await, Body::Ready(_)));
    socket
}

/// The next frame, within 5 s.
async fn next(socket: &mut Socket) -> Body {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("a frame within 5 s")
            .expect("the connection is open")
            .expect("a WebSocket message");
        match message {
            Message::Binary(bytes) => return decode_frame(&bytes).expect("a valid frame"),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("expected a frame, got {other:?}"),
        }
    }
}

/// The close code the gateway sends, within 10 s.
async fn close_code(socket: &mut Socket) -> u16 {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("a close within 10 s");
        match message {
            Some(Ok(Message::Close(Some(frame)))) => return frame.code.into(),
            Some(Ok(_)) => {}
            other => panic!("expected a close frame, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_reloaded_messaging_token_is_sent_without_a_restart() {
    let directory = std::path::PathBuf::from("target")
        .join(format!("gateway-token-reload-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("messaging-token");
    std::fs::write(&file, format!("{MESSAGING_TOKEN}\n")).unwrap();
    let stack = stack_from(0, Duration::from_secs(30), Some(file.clone())).await;
    let (user, device) = person(&stack).await;
    let presented = || stack.presented.lock().unwrap().clone();
    drop(ready(&stack, user, device).await);
    let before = presented();

    let staged = directory.join("staged");
    std::fs::write(&staged, ROTATED_TOKEN).unwrap();
    std::fs::rename(&staged, &file).unwrap();
    let rotated = Some(format!("Bearer {ROTATED_TOKEN}"));
    let mut after = None;
    for _ in 0..50 {
        let (user, device) = person(&stack).await;
        drop(ready(&stack, user, device).await);
        after = presented();
        if after == rotated {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let metrics = reqwest::get(format!("http://{}/metrics", stack.health))
        .await
        .unwrap();
    let content_type = metrics.headers()[reqwest::header::CONTENT_TYPE].clone();
    let metrics = metrics.text().await.unwrap();

    stack.shutdown.cancel();
    stack.server.await.unwrap().unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(before, Some(format!("Bearer {MESSAGING_TOKEN}")));
    assert_eq!(after, rotated, "the gateway never sent the reloaded token");
    assert_eq!(content_type, "text/plain; version=0.0.4; charset=utf-8");
    assert!(
        metrics.contains(
            "push_secret_reload_total{secret=\"PUSH_MESSAGING_TOKEN\",result=\"changed\"} 1\n"
        ),
        "{metrics}"
    );
    assert!(!metrics.contains(MESSAGING_TOKEN) && !metrics.contains(ROTATED_TOKEN));
}

#[tokio::test]
async fn without_reload_the_health_listener_serves_no_metrics() {
    let stack = stack().await;
    let status = reqwest::get(format!("http://{}/metrics", stack.health))
        .await
        .unwrap()
        .status();
    stack.shutdown.cancel();
    stack.server.await.unwrap().unwrap();
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_message_reaches_the_other_device_and_the_sender_gets_its_ack() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;

    let mut bob_socket = connect(&stack).await;
    send(&mut bob_socket, identify(&stack, bob, bob_device)).await;
    let Body::Ready(ready_frame) = next(&mut bob_socket).await else {
        panic!("expected Ready");
    };
    assert_eq!(ready_frame.user_id, id_bytes(bob));
    assert_eq!(ready_frame.device_id, id_bytes(bob_device));
    assert_eq!(ready_frame.heartbeat_ms, 30_000);

    let mut alice_socket = ready(&stack, alice, alice_device).await;
    let client_msg_id = id_bytes(Uuid::now_v7());
    send(
        &mut alice_socket,
        Body::Send(Send {
            client_msg_id: client_msg_id.clone(),
            conversation_id: conversation.clone(),
            content_type: ContentType::Text.into(),
            body: b"hello Bob".to_vec(),
            ..Default::default()
        }),
    )
    .await;
    let ack = loop {
        // Alice's own device is also told about her message.
        match next(&mut alice_socket).await {
            Body::SendAck(ack) => break ack,
            Body::Deliver(_) => {}
            other => panic!("expected SendAck, got {other:?}"),
        }
    };
    assert_eq!(ack.client_msg_id, client_msg_id);
    assert_eq!(ack.seq, 1);

    // Alice's coming online may arrive first.
    let not_presence = |frame: &Body| !matches!(frame, Body::PresenceEvent(_));
    let Body::Deliver(entry) = wait_for(&mut bob_socket, not_presence).await else {
        panic!("expected Deliver");
    };
    assert_eq!(entry.conversation_id, conversation);
    assert_eq!(entry.seq, 1);
    assert_eq!(entry.sender_id, id_bytes(alice));
    assert_eq!(entry.body.as_deref(), Some(b"hello Bob".as_slice()));

    send(
        &mut bob_socket,
        Body::Ack(Ack {
            conversation_id: conversation,
            seq: 1,
        }),
    )
    .await;
    // Frames are handled in order: a Pong after the Ack means the Ack succeeded.
    send(&mut bob_socket, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut bob_socket).await, Body::Pong(Pong {}));
}

/// Connects as a client that shows reactions.
async fn ready_with_reactions(stack: &Stack, user: Uuid, device: Uuid) -> Socket {
    let offered = i32::from(Capability::Reactions);
    let mut socket = connect(stack).await;
    let token = stack.issuer.issue(user, device, now()).0;
    let capabilities = vec![offered];
    let identify = Identify {
        token,
        capabilities,
    };
    send(&mut socket, Body::Identify(identify)).await;
    let Body::Ready(ready) = next(&mut socket).await else {
        panic!("expected Ready");
    };
    assert_eq!(ready.capabilities, [offered]);
    socket
}

#[tokio::test]
async fn a_reaction_reaches_the_clients_that_show_reactions_and_no_other() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut old = ready(&stack, alice, alice_device).await;
    let mut new = ready_with_reactions(&stack, bob, bob_device).await;
    let message = Body::Send(Send {
        client_msg_id: id_bytes(Uuid::now_v7()),
        conversation_id: conversation.clone(),
        content_type: ContentType::Text.into(),
        body: b"hello Bob".to_vec(),
        ..Default::default()
    });
    send(&mut old, message).await;
    let deliver = |frame: &Body| matches!(frame, Body::Deliver(_));
    let Body::Deliver(entry) = wait_for(&mut new, deliver).await else {
        unreachable!("only a Deliver ends the wait");
    };
    wait_for(&mut old, deliver).await;

    let set = SetReaction {
        change_id: id_bytes(Uuid::now_v7()),
        conversation_id: conversation,
        message_id: entry.message_id,
        emoji: "\u{1f44d}".to_owned(),
    };
    let request = v1::Request {
        request_id: 9,
        body: Some(request::Body::SetReaction(set)),
    };
    send(&mut new, Body::Request(request)).await;
    let reaction = |frame: &Body| matches!(frame, Body::ReactionEvent(_));
    let Body::ReactionEvent(event) = wait_for(&mut new, reaction).await else {
        unreachable!("only a ReactionEvent ends the wait");
    };
    assert_eq!(event.user_id, id_bytes(bob));
    assert_eq!(event.target_sender_id, id_bytes(alice));
    assert_eq!((event.emoji.as_str(), event.rev), ("\u{1f44d}", 1));

    // The reaction was published to both; the old client hears nothing before the next Pong.
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(&mut old, Body::Ping(Ping {})).await;
    let not_before = |frame: &Body| matches!(frame, Body::Pong(_) | Body::ReactionEvent(_));
    assert_eq!(wait_for(&mut old, not_before).await, Body::Pong(Pong {}));
}

#[tokio::test]
async fn an_invalid_token_is_closed_with_4001_and_an_expired_one_with_4002() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let elsewhere = AccessTokens::from_seed(&[7; 32], "wss://elsewhere.test/v1/socket").unwrap();
    let stranger = AccessTokens::from_seed(&[8; 32], AUDIENCE).unwrap();
    for token in [
        "not a token".to_owned(),
        String::new(),
        elsewhere.issue(user, device, now()).0,
    ] {
        let mut socket = connect(&stack).await;
        send(
            &mut socket,
            Body::Identify(Identify {
                token,
                capabilities: Vec::new(),
            }),
        )
        .await;
        assert_eq!(close_code(&mut socket).await, 4001);
    }
    // A key the gateway does not hold even after fetching the set again, such as one
    // retired before it started: refresh, never a sign-out.
    let mut socket = connect(&stack).await;
    let token = stranger.issue(user, device, now()).0;
    send(
        &mut socket,
        Body::Identify(Identify {
            token,
            capabilities: Vec::new(),
        }),
    )
    .await;
    assert_eq!(close_code(&mut socket).await, 4002);
    // Expired 90 s ago: past the 60 s leeway. The client refreshes, then reconnects.
    // Expired 45 s ago: inside the leeway, but past the 30 s a connection has to send
    // ReAuth, so refused at once rather than closed right after Ready.
    for expired in [90, 45] {
        let mut socket = connect(&stack).await;
        send(
            &mut socket,
            identify_issued(
                &stack,
                user,
                device,
                now() - push_auth_core::tokens::ACCESS_TOKEN_TTL.as_secs() as i64 - expired,
            ),
        )
        .await;
        let first = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("a message within 10 s");
        assert!(
            matches!(&first, Some(Ok(Message::Close(Some(frame)))) if u16::from(frame.code) == 4002),
            "{first:?}"
        );
    }
}

#[tokio::test]
async fn message_svc_decides_whether_the_tokens_device_may_connect() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;

    // Registered moments ago and not relayed yet: retry shortly, never a sign-out.
    let mut socket = connect(&stack).await;
    send(&mut socket, identify(&stack, user, Uuid::now_v7())).await;
    assert_eq!(close_code(&mut socket).await, 4006);

    // A token issued before the password reset: sign in again.
    let before = now() - 60;
    stack
        .messaging
        .password_reset(UserId(user), None)
        .await
        .unwrap();
    let mut socket = connect(&stack).await;
    send(&mut socket, identify_issued(&stack, user, device, before)).await;
    assert_eq!(close_code(&mut socket).await, 4001);
    let mut socket = connect(&stack).await;
    send(
        &mut socket,
        identify_issued(&stack, user, device, now() + 1),
    )
    .await;
    assert!(matches!(next(&mut socket).await, Body::Ready(_)));

    // A revoked device: stop.
    stack
        .messaging
        .device_revoked(DeviceId(device), UserId(user))
        .await
        .unwrap();
    let mut socket = connect(&stack).await;
    send(
        &mut socket,
        identify_issued(&stack, user, device, now() + 1),
    )
    .await;
    assert_eq!(close_code(&mut socket).await, 4003);
}

#[tokio::test]
async fn a_connection_that_never_identifies_is_closed_after_5_seconds() {
    let stack = stack().await;
    let mut socket = connect(&stack).await;
    assert_eq!(close_code(&mut socket).await, 1002);
}

#[tokio::test]
async fn shutdown_closes_connections_with_4005() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let mut socket = ready(&stack, user, device).await;

    stack.shutdown.cancel();
    assert_eq!(close_code(&mut socket).await, 4005);
    tokio::time::timeout(Duration::from_secs(15), stack.server)
        .await
        .expect("the gateway stops within 15 s")
        .unwrap()
        .expect("a clean stop");
}

/// Spec §12 test 7: ReAuth keeps a connection whose token expires open; without it, 4002.
#[tokio::test]
async fn an_expiring_token_is_announced_and_renewed_by_reauth() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let (other, other_device) = person(&stack).await;
    // Expired 22 s ago, within the leeway: 8 s left to send ReAuth (the lapsed socket's
    // close then comes inside close_code's 10 s wait).
    let issued_at = now() - push_auth_core::tokens::ACCESS_TOKEN_TTL.as_secs() as i64 - 22;
    let mut renewed = connect(&stack).await;
    let mut lapsed = connect(&stack).await;
    for (socket, user, device) in [
        (&mut renewed, user, device),
        (&mut lapsed, other, other_device),
    ] {
        send(socket, identify_issued(&stack, user, device, issued_at)).await;
        assert!(matches!(next(socket).await, Body::Ready(_)));
        assert_eq!(
            next(socket).await,
            Body::AuthExpiring(AuthExpiring { expires_in_s: 0 })
        );
    }
    let (token, _) = stack.issuer.issue(user, device, now());
    send(&mut renewed, Body::ReAuth(ReAuth { token })).await;
    assert_eq!(close_code(&mut lapsed).await, 4002);
    send(&mut renewed, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut renewed).await, Body::Pong(Pong {}));

    // A token of another device cannot renew the connection.
    let (token, _) = stack.issuer.issue(user, Uuid::now_v7(), now());
    send(&mut renewed, Body::ReAuth(ReAuth { token })).await;
    assert_eq!(close_code(&mut renewed).await, 4001);
}

/// The first frame `wanted` accepts, skipping others, within 5 s each.
async fn wait_for(socket: &mut Socket, wanted: impl Fn(&Body) -> bool) -> Body {
    loop {
        let frame = next(socket).await;
        if wanted(&frame) {
            return frame;
        }
    }
}

/// Spec §12 test 6 and the owner's close codes: a revoked device is told to stop (4003),
/// a password reset to sign in again (4001).
#[tokio::test]
async fn a_revocation_and_a_password_reset_close_the_socket_at_once() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let mut alice_socket = ready(&stack, alice, alice_device).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;
    stack
        .messaging
        .device_revoked(DeviceId(alice_device), UserId(alice))
        .await
        .unwrap();
    assert_eq!(close_code(&mut alice_socket).await, 4003);

    // Bob's laptop signed in after the reset, which reaches the gateway later: its newer
    // token keeps it open, while the phone's session from before closes.
    let laptop = Uuid::now_v7();
    stack
        .messaging
        .device_registered(DeviceId(laptop), UserId(bob))
        .await
        .unwrap();
    let mut laptop_socket = connect(&stack).await;
    send(
        &mut laptop_socket,
        identify_issued(&stack, bob, laptop, now() + 10),
    )
    .await;
    assert!(matches!(next(&mut laptop_socket).await, Body::Ready(_)));
    stack
        .messaging
        .password_reset(UserId(bob), None)
        .await
        .unwrap();
    assert_eq!(close_code(&mut bob_socket).await, 4001);
    send(&mut laptop_socket, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut laptop_socket).await, Body::Pong(Pong {}));
}

/// A revocation whose kick was lost still ends the session: the next call message-svc
/// refuses for the revoked device closes the socket with 4003.
#[tokio::test]
async fn a_revoked_device_whose_kick_was_lost_is_closed_on_its_next_call() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, _) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut socket = ready(&stack, alice, alice_device).await;
    // Stored without a kick, as when the kick never reached the gateway.
    stack
        .messaging
        .revoke_device(DeviceId(alice_device))
        .await
        .unwrap();
    send(
        &mut socket,
        Body::Send(Send {
            client_msg_id: id_bytes(Uuid::now_v7()),
            conversation_id: conversation,
            content_type: ContentType::Text.into(),
            body: b"still here?".to_vec(),
            ..Default::default()
        }),
    )
    .await;
    assert_eq!(close_code(&mut socket).await, 4003);
}

/// Spec §7.3, §7.4: the newest connection of a device wins; the older one is told it was
/// opened elsewhere (4007), not that the device was removed (4003).
#[tokio::test]
async fn a_newer_connection_of_the_device_takes_over() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let mut first = ready(&stack, user, device).await;
    let mut second = ready(&stack, user, device).await;
    assert_eq!(close_code(&mut first).await, 4007);
    send(&mut second, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut second).await, Body::Pong(Pong {}));
}

#[tokio::test]
async fn contact_events_receipts_and_read_positions_reach_the_sockets() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let mut alice_socket = ready(&stack, alice, alice_device).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;

    stack
        .messaging
        .contact_request(UserId(alice), UserId(bob))
        .await
        .unwrap();
    let event = |user: Uuid, state: ContactState| {
        Body::ContactEvent(ContactEvent {
            user_id: id_bytes(user),
            state: state.into(),
        })
    };
    assert_eq!(
        next(&mut bob_socket).await,
        event(alice, ContactState::RequestedIn)
    );
    assert_eq!(
        next(&mut alice_socket).await,
        event(bob, ContactState::RequestedOut)
    );
    stack
        .messaging
        .contact_accept(UserId(bob), UserId(alice))
        .await
        .unwrap();
    assert_eq!(
        next(&mut bob_socket).await,
        event(alice, ContactState::Accepted)
    );
    let conversation = stack
        .messaging
        .open_direct(UserId(alice), UserId(bob))
        .await
        .unwrap();
    let conversation = id_bytes(conversation.0);

    send(
        &mut alice_socket,
        Body::Send(Send {
            client_msg_id: id_bytes(Uuid::now_v7()),
            conversation_id: conversation.clone(),
            content_type: ContentType::Text.into(),
            body: b"hello".to_vec(),
            client_ts: None,
            attachments: Vec::new(),
            ..Default::default()
        }),
    )
    .await;
    wait_for(&mut bob_socket, |frame| matches!(frame, Body::Deliver(_))).await;
    send(
        &mut bob_socket,
        Body::Ack(Ack {
            conversation_id: conversation.clone(),
            seq: 1,
        }),
    )
    .await;
    let receipt = |delivered_seq, read_seq| {
        Body::Receipt(Receipt {
            conversation_id: conversation.clone(),
            positions: Some(receipt::Positions::Direct(DirectReceipt {
                user_id: id_bytes(bob),
                delivered_seq,
                read_seq,
            })),
        })
    };
    let delivered = receipt(1, 0);
    let got = wait_for(&mut alice_socket, |frame| matches!(frame, Body::Receipt(_))).await;
    assert_eq!(got, delivered);

    stack
        .messaging
        .read_up_to(UserId(bob), ConversationId(id(&conversation).unwrap()), 1)
        .await
        .unwrap();
    let position = wait_for(&mut bob_socket, |frame| {
        matches!(frame, Body::ReadPosition(_))
    })
    .await;
    assert_eq!(
        position,
        Body::ReadPosition(ReadPosition {
            conversation_id: conversation.clone(),
            read_seq: 1,
        })
    );
    let got = wait_for(&mut alice_socket, |frame| matches!(frame, Body::Receipt(_))).await;
    assert_eq!(got, receipt(1, 1));
}

/// Sends a request and waits for its answer, skipping other frames.
async fn request(socket: &mut Socket, request_id: u64, body: request::Body) -> Body {
    send(
        socket,
        Body::Request(v1::Request {
            request_id,
            body: Some(body),
        }),
    )
    .await;
    wait_for(socket, |frame| match frame {
        Body::Response(response) => response.request_id == request_id,
        Body::Error(error) => error.request_id == Some(request_id),
        _ => false,
    })
    .await
}

/// An agent's contact request under its owner's default `ask` policy waits for the owner:
/// the agent's socket gets `Error{WAITING_FOR_OWNER}` naming the action, and the owner's
/// socket the action as `OutgoingActionEvent`; the agent reads its own settings and
/// actions (spec 2026-11-09 proactive agents).
#[tokio::test]
async fn an_agents_action_waits_for_its_owner_end_to_end() {
    let stack = stack().await;
    let (owner, owner_device) = person(&stack).await;
    let (agent, agent_device) = (Uuid::now_v7(), Uuid::now_v7());
    stack
        .messaging
        .enroll_agent(UserId(owner), UserId(agent))
        .await
        .unwrap();
    stack
        .messaging
        .device_registered(DeviceId(agent_device), UserId(agent))
        .await
        .unwrap();
    let (peer, _) = person(&stack).await;
    let mut owner_socket = ready(&stack, owner, owner_device).await;
    let mut agent_socket = ready(&stack, agent, agent_device).await;

    let ask = request::Body::ContactRequest(ContactRequest {
        user_id: id_bytes(peer),
    });
    let Body::Error(error) = request(&mut agent_socket, 7, ask).await else {
        panic!("the request did not wait");
    };
    assert_eq!(error.code(), ErrorCode::WaitingForOwner);
    assert_eq!(error.request_id, Some(7));
    let action_id = error.action_id.expect("the waiting action's id");
    assert_eq!(action_id.len(), 16);

    let Body::OutgoingActionEvent(event) = wait_for(&mut owner_socket, |frame| {
        matches!(frame, Body::OutgoingActionEvent(_))
    })
    .await
    else {
        unreachable!();
    };
    let action = event.action.unwrap();
    assert_eq!(action.action_id, action_id);
    assert_eq!(action.agent_user_id, id_bytes(agent));
    assert_eq!(action.target_user_id, id_bytes(peer));
    assert_eq!(action.state(), v1::OutgoingState::Waiting);

    let list = request::Body::ListOutgoingActions(v1::ListOutgoingActions {});
    let Body::Response(v1::Response {
        body: Some(response::Body::OutgoingActions(listed)),
        ..
    }) = request(&mut agent_socket, 8, list).await
    else {
        panic!("the agent could not list its actions");
    };
    assert_eq!(listed.actions, [action]);

    // The owner declines: the agent hears of it.
    stack
        .messaging
        .decline_outgoing(UserId(owner), UserId(agent), id(&action_id).unwrap())
        .await
        .unwrap();
    let Body::OutgoingActionEvent(event) = wait_for(&mut agent_socket, |frame| {
        matches!(frame, Body::OutgoingActionEvent(_))
    })
    .await
    else {
        unreachable!();
    };
    assert_eq!(
        event.action.unwrap().state(),
        v1::OutgoingState::OwnerDeclined
    );

    let settings = request::Body::GetAgentSettings(v1::GetAgentSettings {});
    let Body::Response(v1::Response {
        body: Some(response::Body::AgentSettings(settings)),
        ..
    }) = request(&mut agent_socket, 9, settings).await
    else {
        panic!("the agent could not read its settings");
    };
    assert_eq!(settings.requests(), v1::OutgoingPolicy::Ask);
}

/// Every client frame of spec §7.1 travels to message-svc and back; group requests are
/// refused (groups are not offered to apps in the first release).
#[tokio::test]
async fn requests_edits_deletes_and_reads_go_through_and_group_requests_are_refused() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let mut alice_socket = ready(&stack, alice, alice_device).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;

    let ask = request::Body::ContactRequest(ContactRequest {
        user_id: id_bytes(bob),
    });
    let Body::Response(answer) = request(&mut alice_socket, 1, ask).await else {
        panic!("the contact request failed");
    };
    let pending = Contact {
        user_id: id_bytes(bob),
        state: ContactState::RequestedOut.into(),
        audit: None,
    };
    assert_eq!(answer.body, Some(response::Body::Contact(pending)));
    let accept = request::Body::ContactAccept(ContactAccept {
        user_id: id_bytes(alice),
    });
    assert!(matches!(
        request(&mut bob_socket, 2, accept).await,
        Body::Response(_)
    ));
    let open = request::Body::OpenDirect(OpenDirect {
        peer_user_id: id_bytes(bob),
    });
    let Body::Response(v1::Response {
        body: Some(response::Body::DirectOpened(opened)),
        ..
    }) = request(&mut alice_socket, 3, open).await
    else {
        panic!("opening the conversation failed");
    };
    let conversation = opened.conversation_id;

    let client_msg_id = id_bytes(Uuid::now_v7());
    send(
        &mut alice_socket,
        Body::Send(Send {
            client_msg_id: client_msg_id.clone(),
            conversation_id: conversation.clone(),
            content_type: ContentType::Text.into(),
            body: b"hello".to_vec(),
            client_ts: None,
            attachments: Vec::new(),
            ..Default::default()
        }),
    )
    .await;
    let edit_id = id_bytes(Uuid::now_v7());
    send(
        &mut alice_socket,
        Body::Edit(Edit {
            client_msg_id: edit_id.clone(),
            conversation_id: conversation.clone(),
            target: Some(edit::Target::TargetClientMsgId(client_msg_id.clone())),
            body: b"hello, edited".to_vec(),
            client_ts: None,
        }),
    )
    .await;
    let Body::SendAck(edited) = wait_for(
        &mut alice_socket,
        |frame| matches!(frame, Body::SendAck(ack) if ack.client_msg_id == edit_id),
    )
    .await
    else {
        unreachable!();
    };
    assert_eq!(edited.seq, 2);
    let delete_id = id_bytes(Uuid::now_v7());
    send(
        &mut alice_socket,
        Body::Delete(Delete {
            client_msg_id: delete_id.clone(),
            conversation_id: conversation.clone(),
            target: Some(delete::Target::TargetClientMsgId(client_msg_id)),
        }),
    )
    .await;
    let deleted = wait_for(
        &mut alice_socket,
        |frame| matches!(frame, Body::SendAck(ack) if ack.client_msg_id == delete_id),
    )
    .await;
    assert!(matches!(deleted, Body::SendAck(ack) if ack.seq == 3));
    for seq in 1..=3 {
        let Body::Deliver(entry) =
            wait_for(&mut bob_socket, |frame| matches!(frame, Body::Deliver(_))).await
        else {
            unreachable!();
        };
        assert_eq!(entry.seq, seq);
    }
    send(
        &mut bob_socket,
        Body::ReadUpTo(ReadUpTo {
            conversation_id: conversation.clone(),
            seq: 1,
        }),
    )
    .await;
    let position = wait_for(&mut bob_socket, |frame| {
        matches!(frame, Body::ReadPosition(_))
    })
    .await;
    assert!(matches!(position, Body::ReadPosition(read) if read.read_seq == 1));

    // An error answers the request it belongs to.
    let stranger = request::Body::ContactAccept(ContactAccept {
        user_id: id_bytes(Uuid::now_v7()),
    });
    let Body::Error(refused) = request(&mut alice_socket, 4, stranger).await else {
        panic!("accepting a stranger succeeded");
    };
    assert_eq!(refused.code(), ErrorCode::NoPendingRequest);

    let group = request::Body::CreateGroup(CreateGroup {
        title: "Friends".to_owned(),
        member_ids: vec![id_bytes(bob)],
    });
    let Body::Error(refused) = request(&mut alice_socket, 5, group).await else {
        panic!("a group was created");
    };
    assert_eq!(refused.code(), ErrorCode::NotAvailable);
    let list = request::Body::ListConversations(ListConversations::default());
    let Body::Response(v1::Response {
        body: Some(response::Body::Conversations(listed)),
        ..
    }) = request(&mut alice_socket, 6, list).await
    else {
        panic!("listing failed");
    };
    assert_eq!(
        listed.conversations.len(),
        1,
        "only the direct conversation"
    );
}

/// Invite codes cannot be guessed at speed: after 20 redeems in an hour a user is told to
/// wait, whatever the codes (spec §5.5).
#[tokio::test]
async fn redeeming_invites_is_rate_limited() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let mut socket = ready(&stack, user, device).await;
    let guess = || request::Body::RedeemInvite(RedeemInvite::of("0000000000"));
    for attempt in 1..=20 {
        let Body::Error(error) = request(&mut socket, attempt, guess()).await else {
            panic!("a made-up code was redeemed");
        };
        assert_eq!(error.code(), ErrorCode::InviteNotFound);
    }
    let Body::Error(error) = request(&mut socket, 21, guess()).await else {
        panic!("a made-up code was redeemed");
    };
    assert_eq!(error.code(), ErrorCode::RateLimited);
    assert!(error.retryable);
    assert!(error.retry_after_s.is_some_and(|seconds| seconds > 3000));
    // Other requests still work.
    let list = request::Body::ListContacts(ListContacts {});
    assert!(matches!(
        request(&mut socket, 22, list).await,
        Body::Response(_)
    ));
}

/// A user's writes are limited across their devices: past 120 a minute, a write is
/// answered with a retryable `RATE_LIMITED` carrying its `client_msg_id`, and the
/// connection stays open.
#[tokio::test]
async fn writes_past_the_users_quota_are_refused_for_their_client_msg_id() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, _) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut socket = ready(&stack, alice, alice_device).await;
    let send_one = |id: Vec<u8>| {
        Body::Send(Send {
            client_msg_id: id,
            conversation_id: conversation.clone(),
            content_type: ContentType::Text.into(),
            body: b"hello".to_vec(),
            client_ts: None,
            attachments: Vec::new(),
            ..Default::default()
        })
    };
    // Paced under the frame budget (100 at once, then 20 a second).
    for sent in 0..120 {
        if sent == 90 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        send(&mut socket, send_one(id_bytes(Uuid::now_v7()))).await;
        let answer = wait_for(&mut socket, |body| {
            matches!(body, Body::SendAck(_) | Body::Error(_))
        })
        .await;
        assert!(matches!(answer, Body::SendAck(_)), "{answer:?}");
    }
    let refused_id = id_bytes(Uuid::now_v7());
    send(&mut socket, send_one(refused_id.clone())).await;
    let Body::Error(error) = wait_for(&mut socket, |body| {
        matches!(body, Body::SendAck(_) | Body::Error(_))
    })
    .await
    else {
        panic!("the 121st write of the minute was stored");
    };
    assert_eq!(error.code(), ErrorCode::RateLimited);
    assert!(error.retryable);
    assert_eq!(error.client_msg_id, Some(refused_id));
    assert!(error.retry_after_s.is_some_and(|seconds| seconds <= 60));
    send(&mut socket, Body::Ping(Ping {})).await;
    assert_eq!(
        wait_for(&mut socket, |body| matches!(body, Body::Pong(_))).await,
        Body::Pong(Pong {})
    );
}

/// A connection that floods the gateway with frames is closed with 4004.
#[tokio::test]
async fn too_many_frames_close_the_connection_with_4004() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let mut socket = ready(&stack, user, device).await;
    for _ in 0..150 {
        send(&mut socket, Body::Ping(Ping {})).await;
    }
    assert_eq!(close_code(&mut socket).await, 4004);
}

/// A client that stops sending frames is gone (or behind a half-open connection): it is
/// closed after two and a half heartbeats without a frame.
#[tokio::test]
async fn a_silent_client_is_closed_after_two_and_a_half_heartbeats() {
    let stack = stack_with(0, Duration::from_secs(1)).await;
    let (user, device) = person(&stack).await;
    let mut socket = ready(&stack, user, device).await;
    let started = std::time::Instant::now();
    send(&mut socket, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut socket).await, Body::Pong(Pong {}));
    assert_eq!(close_code(&mut socket).await, 1008);
    assert!(started.elapsed() >= Duration::from_millis(2500));
}

/// A message over the 128 KiB limit ends the connection with 1009 (message too big).
#[tokio::test]
async fn an_oversized_frame_is_closed_with_1009() {
    let stack = stack().await;
    let (user, device) = person(&stack).await;
    let mut socket = ready(&stack, user, device).await;
    socket
        .send(Message::Binary(vec![0u8; MAX_FRAME_BYTES + 1].into()))
        .await
        .unwrap();
    assert_eq!(close_code(&mut socket).await, 1009);
}

/// Alice and Bob, one device each, as contacts with a direct conversation; and `count`
/// messages from Alice in it, sent through message-svc before anyone connects.
async fn chat_with_backlog(stack: &Stack, count: u32) -> ((Uuid, Uuid), (Uuid, Uuid), Vec<u8>) {
    let (alice, alice_device) = person(stack).await;
    let (bob, bob_device) = person(stack).await;
    let conversation = direct_chat(stack, alice, bob).await;

    // As the gateway calls it: with its internal token.
    let channel = tonic::transport::Channel::from_shared(stack.message_svc.clone())
        .unwrap()
        .connect()
        .await
        .unwrap();
    let bearer: tonic::metadata::MetadataValue<_> =
        format!("Bearer {MESSAGING_TOKEN}").parse().unwrap();
    let mut messaging =
        MessagingClient::with_interceptor(channel, move |mut request: Request<()>| {
            request
                .metadata_mut()
                .insert("authorization", bearer.clone());
            Ok(request)
        });
    for n in 0..count {
        messaging
            .send(SendRequest {
                user_id: id_bytes(alice),
                device_id: id_bytes(alice_device),
                send: Some(Send {
                    client_msg_id: id_bytes(Uuid::now_v7()),
                    conversation_id: conversation.clone(),
                    content_type: ContentType::Text.into(),
                    body: format!("message {n}").into_bytes(),
                    ..Default::default()
                }),
            })
            .await
            .unwrap();
    }
    ((alice, alice_device), (bob, bob_device), conversation)
}

#[tokio::test]
async fn a_backlog_larger_than_one_sync_batch_is_delivered_as_the_device_acks() {
    let stack = stack().await;
    let backlog = MAX_SYNC_BATCH + 1;
    let (_alice, (bob, bob_device), conversation) = chat_with_backlog(&stack, backlog).await;

    let mut socket = connect(&stack).await;
    send(&mut socket, identify(&stack, bob, bob_device)).await;
    assert!(matches!(next(&mut socket).await, Body::Ready(_)));
    for expected in 1..=i64::from(MAX_SYNC_BATCH) {
        let Body::Deliver(entry) = next(&mut socket).await else {
            panic!("expected Deliver {expected}");
        };
        assert_eq!(entry.seq, expected);
    }

    // Nothing rings Bob's channel again: only his ack can bring the rest.
    send(
        &mut socket,
        Body::Ack(Ack {
            conversation_id: conversation,
            seq: i64::from(MAX_SYNC_BATCH),
        }),
    )
    .await;
    let Body::Deliver(entry) = next(&mut socket).await else {
        panic!("expected the last Deliver");
    };
    assert_eq!(entry.seq, i64::from(backlog));
}

#[tokio::test]
async fn a_failed_sync_is_retried() {
    let stack = stack_with(1, Duration::from_secs(30)).await;
    let (_alice, (bob, bob_device), _conversation) = chat_with_backlog(&stack, 1).await;

    let mut socket = connect(&stack).await;
    send(&mut socket, identify(&stack, bob, bob_device)).await;
    assert!(matches!(next(&mut socket).await, Body::Ready(_)));
    // The sync after Ready fails; nothing rings Bob's channel, so only a retry delivers.
    let Body::Deliver(entry) = next(&mut socket).await else {
        panic!("expected Deliver");
    };
    assert_eq!(entry.seq, 1);
}

/// An `Activity` frame.
fn activity(conversation: &[u8], state: v1::ActivityState, label: Option<&str>) -> Body {
    Body::Activity(v1::Activity {
        conversation_id: conversation.to_vec(),
        state: state.into(),
        label: label.map(str::to_owned),
    })
}

/// The next `ActivityEvent`, skipping other frames, within 5 s each.
async fn next_activity(socket: &mut Socket) -> v1::ActivityEvent {
    let Body::ActivityEvent(event) =
        wait_for(socket, |body| matches!(body, Body::ActivityEvent(_))).await
    else {
        unreachable!("wait_for returns what it waited for");
    };
    event
}

/// Every `ActivityEvent` that arrives within `window`, skipping other frames.
async fn activities_within(socket: &mut Socket, window: Duration) -> Vec<v1::ActivityEvent> {
    let deadline = tokio::time::Instant::now() + window;
    let mut events = Vec::new();
    while let Ok(message) = tokio::time::timeout_at(deadline, socket.next()).await {
        let message = message
            .expect("the connection is open")
            .expect("a WebSocket message");
        if let Message::Binary(bytes) = message
            && let Body::ActivityEvent(event) = decode_frame(&bytes).expect("a valid frame")
        {
            events.push(event);
        }
    }
    events
}

/// Alice (two devices), Bob and Carol, with direct conversations Alice–Bob and
/// Alice–Carol.
#[tokio::test]
async fn an_activity_reaches_the_other_members_and_not_other_conversations() {
    let stack = stack().await;
    let (alice, alice_phone) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let (carol, carol_device) = person(&stack).await;
    let alice_laptop = Uuid::now_v7();
    stack
        .messaging
        .device_registered(DeviceId(alice_laptop), UserId(alice))
        .await
        .unwrap();
    let with_bob = direct_chat(&stack, alice, bob).await;
    direct_chat(&stack, alice, carol).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;
    let mut carol_socket = ready(&stack, carol, carol_device).await;
    let mut laptop_socket = ready(&stack, alice, alice_laptop).await;
    let mut phone_socket = ready(&stack, alice, alice_phone).await;

    send(
        &mut phone_socket,
        activity(&with_bob, v1::ActivityState::Working, Some("running tests")),
    )
    .await;
    assert_eq!(
        next_activity(&mut bob_socket).await,
        v1::ActivityEvent {
            conversation_id: with_bob,
            user_id: id_bytes(alice),
            state: v1::ActivityState::Working.into(),
            label: Some("running tests".to_owned()),
            ttl_ms: 30_000,
        }
    );
    // Not a member of that conversation, and the sender's own other device.
    let window = Duration::from_millis(500);
    assert_eq!(activities_within(&mut carol_socket, window).await, []);
    assert_eq!(activities_within(&mut laptop_socket, window).await, []);
    // Nothing answers a good activity.
    assert_eq!(activities_within(&mut phone_socket, window).await, []);
    send(&mut phone_socket, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut phone_socket).await, Body::Pong(Pong {}));
}

/// A connection that ends while its activity lasts tells the others it went idle.
#[tokio::test]
async fn an_activity_ends_with_idle_on_disconnect() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;
    let mut alice_socket = ready(&stack, alice, alice_device).await;
    send(
        &mut alice_socket,
        activity(&conversation, v1::ActivityState::Working, Some("compiling")),
    )
    .await;
    assert_eq!(
        next_activity(&mut bob_socket).await.state(),
        v1::ActivityState::Working
    );

    alice_socket.close(None).await.unwrap();
    assert_eq!(
        next_activity(&mut bob_socket).await,
        v1::ActivityEvent {
            conversation_id: conversation,
            user_id: id_bytes(alice),
            state: v1::ActivityState::Idle.into(),
            label: None,
            ttl_ms: 0,
        }
    );
}

/// Ten activities at once: two go out, the latest of the rest a second later, and nothing
/// else.
#[tokio::test]
async fn the_activity_rate_limit_holds() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;
    let mut alice_socket = ready(&stack, alice, alice_device).await;
    let mut last = None;
    for step in 0..10 {
        let state = if step % 2 == 0 {
            v1::ActivityState::Typing
        } else {
            v1::ActivityState::Working
        };
        let label = format!("step {step}");
        send(
            &mut alice_socket,
            activity(&conversation, state, Some(&label)),
        )
        .await;
        last = Some((state, label));
    }
    let events = activities_within(&mut bob_socket, Duration::from_millis(2500)).await;
    assert!(
        (1..=3).contains(&events.len()),
        "at most 2 at once and 1 trailing: {events:?}"
    );
    let (state, label) = last.unwrap();
    let final_event = events.last().unwrap();
    assert_eq!(final_event.state(), state);
    assert_eq!(final_event.label.as_deref(), Some(label.as_str()));
}

/// An activity in a conversation the sender is not in is refused, never retryable, with
/// no ids; the connection stays open.
#[tokio::test]
async fn an_activity_in_a_foreign_conversation_is_refused() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, _) = person(&stack).await;
    let (carol, _) = person(&stack).await;
    let theirs = direct_chat(&stack, bob, carol).await;
    let mut socket = ready(&stack, alice, alice_device).await;
    send(
        &mut socket,
        activity(&theirs, v1::ActivityState::Typing, None),
    )
    .await;
    let Body::Error(error) = wait_for(&mut socket, |body| matches!(body, Body::Error(_))).await
    else {
        unreachable!("wait_for returns what it waited for");
    };
    assert_eq!(error.code(), ErrorCode::NotMember);
    assert!(!error.retryable);
    assert_eq!(error.client_msg_id, None);
    assert_eq!(error.request_id, None);
    send(&mut socket, Body::Ping(Ping {})).await;
    assert_eq!(next(&mut socket).await, Body::Pong(Pong {}));
}

/// A connection taken over by a newer one of the same device announces no idle: the
/// device is live again and keeps its activity fresh itself.
#[tokio::test]
async fn a_taken_over_connection_announces_no_idle() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;
    let mut first = ready(&stack, alice, alice_device).await;
    send(
        &mut first,
        activity(&conversation, v1::ActivityState::Working, Some("compiling")),
    )
    .await;
    assert_eq!(
        next_activity(&mut bob_socket).await.state(),
        v1::ActivityState::Working
    );

    let _second = ready(&stack, alice, alice_device).await;
    assert_eq!(close_code(&mut first).await, 4007);
    // Answers the close, so the gateway is done with the connection at once.
    while first.next().await.is_some() {}
    assert_eq!(
        activities_within(&mut bob_socket, Duration::from_secs(1)).await,
        []
    );
}

/// What a contact sees of `user` online.
fn online(user: Uuid) -> v1::Presence {
    v1::Presence {
        user_id: id_bytes(user),
        state: v1::PresenceState::Online.into(),
        last_seen: None,
    }
}

/// What a viewer who may not see `user`'s presence sees.
fn unknown(user: Uuid) -> v1::Presence {
    v1::Presence {
        user_id: id_bytes(user),
        state: v1::PresenceState::Unknown.into(),
        last_seen: None,
    }
}

/// The presence of the first `PresenceEvent` that arrives within `window`, skipping other
/// frames.
async fn next_presence(socket: &mut Socket, window: Duration) -> v1::Presence {
    let deadline = tokio::time::Instant::now() + window;
    loop {
        let message = tokio::time::timeout_at(deadline, socket.next())
            .await
            .expect("a PresenceEvent in time")
            .expect("the connection is open")
            .expect("a WebSocket message");
        if let Message::Binary(bytes) = message
            && let Body::PresenceEvent(event) = decode_frame(&bytes).expect("a valid frame")
        {
            return event.presence.expect("a presence");
        }
    }
}

/// The presence of every `PresenceEvent` that arrives within `window`, skipping other
/// frames.
async fn presences_within(socket: &mut Socket, window: Duration) -> Vec<v1::Presence> {
    let deadline = tokio::time::Instant::now() + window;
    let mut presences = Vec::new();
    while let Ok(message) = tokio::time::timeout_at(deadline, socket.next()).await {
        let message = message
            .expect("the connection is open")
            .expect("a WebSocket message");
        if let Message::Binary(bytes) = message
            && let Body::PresenceEvent(event) = decode_frame(&bytes).expect("a valid frame")
        {
            presences.push(event.presence.expect("a presence"));
        }
    }
    presences
}

/// `GetPresence` for `users`.
async fn get_presence(socket: &mut Socket, request_id: u64, users: &[Uuid]) -> Vec<v1::Presence> {
    let ask = request::Body::GetPresence(v1::GetPresence {
        user_ids: users.iter().copied().map(id_bytes).collect(),
    });
    let Body::Response(v1::Response {
        body: Some(response::Body::Presences(list)),
        ..
    }) = request(socket, request_id, ask).await
    else {
        panic!("GetPresence failed");
    };
    list.presences
}

/// `SetPresenceSharing` to `share`.
async fn share_presence(socket: &mut Socket, request_id: u64, share: bool) {
    let set = request::Body::SetPresenceSharing(v1::SetPresenceSharing { share: Some(share) });
    assert_eq!(
        request(socket, request_id, set).await,
        Body::Response(v1::Response {
            request_id,
            body: Some(response::Body::PresenceSharing(v1::PresenceSharing {
                share
            })),
        })
    );
}

/// How long a positive presence wait may take.
const PRESENCE_WAIT: Duration = Duration::from_secs(5);

/// Online while any device holds a lease; offline (with the last-seen minute) once the
/// last one's grace ended.
#[tokio::test]
async fn presence_flips_with_connect_and_disconnect_across_all_devices() {
    let stack = stack().await;
    let (alice, alice_phone) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    let alice_laptop = Uuid::now_v7();
    stack
        .messaging
        .device_registered(DeviceId(alice_laptop), UserId(alice))
        .await
        .unwrap();
    direct_chat(&stack, alice, bob).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;
    let offline_at_first = get_presence(&mut bob_socket, 1, &[alice]).await;
    assert_eq!(offline_at_first[0].state(), v1::PresenceState::Offline);

    let mut phone_socket = ready(&stack, alice, alice_phone).await;
    assert_eq!(
        next_presence(&mut bob_socket, PRESENCE_WAIT).await,
        online(alice)
    );
    assert_eq!(
        get_presence(&mut bob_socket, 2, &[alice]).await,
        [online(alice)]
    );

    let mut laptop_socket = ready(&stack, alice, alice_laptop).await;
    let quiet = Duration::from_millis(700);
    assert_eq!(presences_within(&mut bob_socket, quiet).await, []);
    phone_socket.close(None).await.unwrap();
    assert_eq!(
        presences_within(&mut bob_socket, PRESENCE_GRACE + quiet).await,
        []
    );
    assert_eq!(
        get_presence(&mut bob_socket, 3, &[alice]).await,
        [online(alice)]
    );

    laptop_socket.close(None).await.unwrap();
    let offline = next_presence(&mut bob_socket, PRESENCE_GRACE + Duration::from_secs(3)).await;
    assert_eq!(offline.user_id, id_bytes(alice));
    assert_eq!(offline.state(), v1::PresenceState::Offline);
    let last_seen = offline.last_seen.expect("the last-seen minute");
    assert_eq!(last_seen % 60_000_000, 0, "a whole minute: {last_seen}");
    let now_micros = now() * 1_000_000;
    assert!(
        (now_micros - 120_000_000..=now_micros).contains(&last_seen),
        "{last_seen} is recent"
    );
    assert_eq!(get_presence(&mut bob_socket, 4, &[alice]).await, [offline]);
}

/// A network blip: the closed connection's grace covers the reconnect.
#[tokio::test]
async fn a_reconnect_within_the_grace_is_not_announced() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    direct_chat(&stack, alice, bob).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;
    let mut alice_socket = ready(&stack, alice, alice_device).await;
    assert_eq!(
        next_presence(&mut bob_socket, PRESENCE_WAIT).await,
        online(alice)
    );

    alice_socket.close(None).await.unwrap();
    let _again = ready(&stack, alice, alice_device).await;
    assert_eq!(
        presences_within(&mut bob_socket, PRESENCE_GRACE + Duration::from_secs(1)).await,
        []
    );
    assert_eq!(
        get_presence(&mut bob_socket, 1, &[alice]).await,
        [online(alice)]
    );
}

#[tokio::test]
async fn a_non_contact_sees_unknown() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (carol, carol_device) = person(&stack).await;
    let mut carol_socket = ready(&stack, carol, carol_device).await;
    let _alice_socket = ready(&stack, alice, alice_device).await;
    assert_eq!(
        presences_within(&mut carol_socket, Duration::from_millis(700)).await,
        []
    );
    assert_eq!(
        get_presence(&mut carol_socket, 1, &[alice]).await,
        [unknown(alice)]
    );
}

/// Hiding is pushed at once and is reciprocal; showing again pushes the current state.
#[tokio::test]
async fn opting_out_hides_presence() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    direct_chat(&stack, alice, bob).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;
    let mut alice_socket = ready(&stack, alice, alice_device).await;
    assert_eq!(
        next_presence(&mut bob_socket, PRESENCE_WAIT).await,
        online(alice)
    );

    share_presence(&mut alice_socket, 1, false).await;
    assert_eq!(
        next_presence(&mut bob_socket, PRESENCE_WAIT).await,
        unknown(alice)
    );
    assert_eq!(
        get_presence(&mut bob_socket, 2, &[alice]).await,
        [unknown(alice)]
    );
    assert_eq!(
        get_presence(&mut alice_socket, 3, &[bob]).await,
        [unknown(bob)]
    );

    share_presence(&mut alice_socket, 4, true).await;
    assert_eq!(
        next_presence(&mut bob_socket, PRESENCE_WAIT).await,
        online(alice)
    );
}

#[tokio::test]
async fn a_blocked_contact_sees_unknown() {
    let stack = stack().await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_device) = person(&stack).await;
    direct_chat(&stack, alice, bob).await;
    let mut bob_socket = ready(&stack, bob, bob_device).await;
    let _alice_socket = ready(&stack, alice, alice_device).await;
    assert_eq!(
        next_presence(&mut bob_socket, PRESENCE_WAIT).await,
        online(alice)
    );

    stack
        .messaging
        .contact_block(UserId(alice), UserId(bob))
        .await
        .unwrap();
    assert_eq!(
        next_presence(&mut bob_socket, PRESENCE_WAIT).await,
        unknown(alice)
    );
    assert_eq!(
        get_presence(&mut bob_socket, 1, &[alice]).await,
        [unknown(alice)]
    );
}
