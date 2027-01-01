//! Image attachments through the gateway (image attachments design §1, §2): the HTTP
//! upload and download routes, the capability in `Ready`, and the fallback for clients
//! without it, in front of message-svc's `Messaging` and `Attachments` APIs (on the
//! in-memory store) and a real Redis (Docker must be running).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use push_auth_core::tokens::AccessTokens;
use push_credentials::ReloadableSecret;
use push_domain::{
    AttachmentFileStore, AttachmentId, AttachmentStore, DeviceId, InMemoryStore, Messaging, Quota,
    SystemClock, UserId,
};
use push_gateway::{Config, serve};
use push_message_svc::{
    AgentOwnersApi, AttachmentSettings, AttachmentsApi, FilesConfig, HashBlocklist, InternalToken,
    LinkKeys, MessagingApi, RedisNotifier,
};
use push_proto::internal::v1::agent_owners_server::AgentOwners as _;
use push_proto::internal::v1::attachments_server::AttachmentsServer;
use push_proto::internal::v1::messaging_server::MessagingServer;
use push_proto::internal::v1::upload_sessions_server::UploadSessionsServer;
use push_proto::internal::v1::{AgentAttachmentLinkRequest, AgentRef};
use push_proto::v1::frame::Body;
use push_proto::v1::{
    self, AttachmentRef, Capability, ContentType, Deliver, Identify, Send, SendAck, delete, edit,
    request, response,
};
use push_proto::{DownloadMethods, decode_frame, encode_frame, id_bytes};
use sha2::Digest as _;
use testcontainers_modules::redis::Redis;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const AUDIENCE: &str = "ws://push.test/v1/socket";
const MESSAGING_TOKEN: &str = "messaging-token-for-the-attachment-tests";
/// Base64 of 32 bytes: message-svc's link key.
const LINK_KEY: &str = "BQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQU=";
/// The gateway's upload limit in these tests: small, so going over it is cheap.
const MAX_BYTES: u64 = 4096;

struct Stack {
    _redis: ContainerAsync<Redis>,
    messaging: Arc<Messaging<InMemoryStore, SystemClock, RedisNotifier>>,
    issuer: AccessTokens,
    gateway: SocketAddr,
    shutdown: CancellationToken,
    server: JoinHandle<anyhow::Result<()>>,
}

impl Stack {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.gateway)
    }

    fn token(&self, user: Uuid, device: Uuid) -> String {
        self.issuer.issue(user, device, now()).0
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.server.await.unwrap().unwrap();
    }
}

/// Redis, message-svc with attachments and files on (`uploads_per_hour` per user), auth-svc's
/// key set, and the gateway with its attachment routes on or off.
async fn stack(gateway_attachments: bool, uploads_per_hour: u32) -> Stack {
    stack_with(gateway_attachments, uploads_per_hour, |_| {}).await
}

/// [`stack`], with `tweak` applied to message-svc's attachment settings.
async fn stack_with(
    gateway_attachments: bool,
    uploads_per_hour: u32,
    tweak: impl FnOnce(&mut AttachmentSettings),
) -> Stack {
    stack_between(gateway_attachments, uploads_per_hour, None, tweak).await
}

/// [`stack_with`], where the gateway may take other forms of download than message-svc.
async fn stack_between(
    gateway_attachments: bool,
    uploads_per_hour: u32,
    gateway_methods: Option<DownloadMethods>,
    tweak: impl FnOnce(&mut AttachmentSettings),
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
    let mut settings = AttachmentSettings::new(ReloadableSecret::fixed(
        LinkKeys::build(LINK_KEY, None).unwrap(),
    ));
    settings.quota = Quota {
        uploads_per_hour,
        ..Quota::default()
    };
    settings.files = FilesConfig::from_lookup(&|name| {
        (name == "PUSH_ATTACHMENT_FILES_ENABLED").then(|| "true".to_owned())
    })
    .unwrap();
    tweak(&mut settings);
    let messaging = Arc::new(
        Messaging::new(InMemoryStore::default(), SystemClock, notifier)
            .with_attachments(true)
            .with_max_files_per_message(settings.max_files_per_message()),
    );
    let grpc = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let message_svc = format!("http://{}", grpc.local_addr().unwrap());
    let guard = InternalToken::messaging(Some(MESSAGING_TOKEN.to_owned()));
    let attachments = AttachmentsApi::new(Arc::clone(&messaging), Some(settings.clone()));
    let sessions = attachments.upload_sessions();
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(MessagingServer::with_interceptor(
                MessagingApi::with_presence(Arc::clone(&messaging), presence)
                    .with_attachments(settings.clone()),
                guard.clone(),
            ))
            .add_service(AttachmentsServer::with_interceptor(
                attachments,
                guard.clone(),
            ))
            .add_service(UploadSessionsServer::with_interceptor(sessions, guard))
            .serve_with_incoming(TcpListenerStream::new(grpc)),
    );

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
        message_svc_url: message_svc,
        messaging_token: MESSAGING_TOKEN.to_owned(),
        redis: push_credentials::RedisTarget::Password { url: redis_url },
        azure: None,
        auth_url,
        token_audience: AUDIENCE.to_owned(),
        listen_addr: gateway,
        health_addr: health.local_addr().unwrap(),
        heartbeat: Duration::from_secs(30),
        groups: false,
        client_ip_header: None,
        presence_grace: Duration::from_millis(300),
        calls: false,
        call_attempts_per_hour: 30,
        attachments: gateway_attachments,
        attachment_max_bytes: MAX_BYTES,
        attachment_max_concurrent_requests: 64,
        attachment_download_methods: gateway_methods.unwrap_or(settings.download_methods),
        limits: Default::default(),
        reload: None,
    };
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(serve(config, listener, health, shutdown.clone()));
    let stack = Stack {
        _redis: redis,
        messaging,
        issuer,
        gateway,
        shutdown,
        server,
    };
    // The routes need the token keys: wait until the gateway has fetched them.
    let (user, device) = person(&stack).await;
    drop(ready(&stack, user, device, &[]).await);
    stack
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

async fn person(stack: &Stack) -> (Uuid, Uuid) {
    let (user, device) = (Uuid::now_v7(), Uuid::now_v7());
    stack
        .messaging
        .device_registered(DeviceId(device), UserId(user))
        .await
        .unwrap();
    (user, device)
}

async fn another_device(stack: &Stack, user: Uuid) -> Uuid {
    let device = Uuid::now_v7();
    stack
        .messaging
        .device_registered(DeviceId(device), UserId(user))
        .await
        .unwrap();
    device
}

async fn direct_chat(stack: &Stack, alice: Uuid, bob: Uuid) -> Vec<u8> {
    let (alice, bob) = (UserId(alice), UserId(bob));
    stack.messaging.contact_request(alice, bob).await.unwrap();
    stack.messaging.contact_accept(bob, alice).await.unwrap();
    id_bytes(stack.messaging.open_direct(alice, bob).await.unwrap().0)
}

async fn send(socket: &mut Socket, body: Body) {
    socket
        .send(Message::Binary(encode_frame(body).into()))
        .await
        .unwrap();
}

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

async fn wait_for(socket: &mut Socket, wanted: impl Fn(&Body) -> bool) -> Body {
    loop {
        let frame = next(socket).await;
        if wanted(&frame) {
            return frame;
        }
    }
}

/// Connects and identifies advertising `capabilities`; returns the socket and `Ready`'s
/// capabilities.
async fn connect(
    stack: &Stack,
    user: Uuid,
    device: Uuid,
    capabilities: &[Capability],
) -> (Socket, v1::Ready) {
    let (mut socket, _) = connect_async(format!("ws://{}/v1/socket", stack.gateway))
        .await
        .expect("connect to the gateway");
    let identify = Identify {
        token: stack.token(user, device),
        capabilities: capabilities.iter().map(|&c| c.into()).collect(),
        ..Identify::default()
    };
    send(&mut socket, Body::Identify(identify)).await;
    let Body::Ready(ready) = next(&mut socket).await else {
        panic!("expected Ready");
    };
    (socket, ready)
}

async fn ready(stack: &Stack, user: Uuid, device: Uuid, capabilities: &[Capability]) -> Socket {
    connect(stack, user, device, capabilities).await.0
}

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

/// A PNG of `side` × `side` pixels.
fn png(side: u32) -> Vec<u8> {
    let image = image::RgbImage::from_fn(side, side, |x, y| image::Rgb([x as u8, y as u8, 7]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

async fn upload(
    stack: &Stack,
    token: Option<&str>,
    kind: &str,
    body: Vec<u8>,
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(stack.url("/v1/attachments"))
        .header(reqwest::header::CONTENT_TYPE, kind)
        .body(body);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request.send().await.unwrap()
}

async fn error_of(response: reqwest::Response) -> String {
    assert_eq!(
        response.headers()[reqwest::header::CONTENT_TYPE],
        "application/json"
    );
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    let body: serde_json::Value = response.json().await.unwrap();
    assert!(body["message"].is_string(), "{body}");
    body["error"].as_str().unwrap().to_owned()
}

/// Uploads a PNG as `user`'s `device`; the attachment id.
async fn uploaded(stack: &Stack, user: Uuid, device: Uuid, image: Vec<u8>) -> Uuid {
    let response = upload(stack, Some(&stack.token(user, device)), "image/png", image).await;
    assert_eq!(response.status(), 201);
    assert_eq!(
        response.headers()[reqwest::header::CONTENT_TYPE],
        "application/json"
    );
    let body: serde_json::Value = response.json().await.unwrap();
    assert!(body["expires_at"].as_i64().unwrap() > now() * 1_000_000);
    body["attachment_id"].as_str().unwrap().parse().unwrap()
}

/// A raw HTTP/1.1 exchange: writes `head` then `body`, reads the whole answer; its
/// status and headers (lower-case names).
async fn raw(stack: &Stack, head: String, body: &[u8]) -> (u16, Vec<(String, String)>) {
    let mut stream = TcpStream::connect(stack.gateway).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    // The gateway may answer and close before taking everything.
    let _ = stream.write_all(body).await;
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut answer)).await;
    let text = String::from_utf8_lossy(&answer);
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    (status, headers)
}

fn message(conversation: &[u8], caption: &str, attachments: &[Uuid]) -> Body {
    Body::Send(Send {
        client_msg_id: id_bytes(Uuid::now_v7()),
        conversation_id: conversation.to_vec(),
        content_type: ContentType::Text.into(),
        body: caption.as_bytes().to_vec(),
        client_ts: None,
        attachments: attachments
            .iter()
            .map(|&id| AttachmentRef {
                attachment_id: id_bytes(id),
            })
            .collect(),
        ..Default::default()
    })
}

async fn deliver(socket: &mut Socket) -> Deliver {
    let Body::Deliver(entry) = wait_for(socket, |frame| matches!(frame, Body::Deliver(_))).await
    else {
        unreachable!();
    };
    entry
}

async fn history(socket: &mut Socket, request_id: u64, conversation: &[u8]) -> Vec<Deliver> {
    let fetch = request::Body::FetchHistory(v1::FetchHistory {
        conversation_id: conversation.to_vec(),
        before_seq: None,
        limit: 0,
    });
    let Body::Response(v1::Response {
        body: Some(response::Body::History(page)),
        ..
    }) = request(socket, request_id, fetch).await
    else {
        panic!("no history");
    };
    page.entries
}

#[tokio::test]
async fn ready_offers_attachments_only_when_the_gateway_serves_them() {
    let on = stack(true, 60).await;
    let (user, device) = person(&on).await;
    let (_, offered) = connect(&on, user, device, &[]).await;
    assert_eq!(offered.attachment_max_bytes, MAX_BYTES);
    assert!(
        offered
            .capabilities
            .contains(&Capability::Attachments.into()),
        "{offered:?}"
    );
    on.stop().await;

    let off = stack(false, 60).await;
    let (user, device) = person(&off).await;
    let (_, offered) = connect(&off, user, device, &[Capability::Attachments]).await;
    assert_eq!(offered.attachment_max_bytes, 0);
    assert!(
        !offered
            .capabilities
            .contains(&Capability::Attachments.into()),
        "{offered:?}"
    );
    let refused = upload(&off, Some(&off.token(user, device)), "image/png", png(4)).await;
    assert_eq!(refused.status(), 404, "no route while attachments are off");
    off.stop().await;
}

#[tokio::test]
async fn a_send_with_attachments_on_a_connection_without_the_capability_is_not_available() {
    let stack = stack(true, 60).await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, _) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let attachment = uploaded(&stack, alice, alice_device, png(8)).await;
    let mut old_socket = ready(&stack, alice, alice_device, &[]).await;

    let send_frame = message(&conversation, "look", &[attachment]);
    let Body::Send(Send { client_msg_id, .. }) = &send_frame else {
        unreachable!();
    };
    let client_msg_id = client_msg_id.clone();
    send(&mut old_socket, send_frame).await;
    let Body::Error(error) = wait_for(&mut old_socket, |frame| {
        matches!(frame, Body::Error(_) | Body::SendAck(_))
    })
    .await
    else {
        panic!("the send was accepted");
    };
    assert_eq!(error.code(), v1::ErrorCode::NotAvailable);
    assert!(!error.retryable);
    assert_eq!(error.client_msg_id, Some(client_msg_id));
    assert!(
        history(&mut old_socket, 1, &conversation).await.is_empty(),
        "nothing was stored"
    );
    stack.stop().await;
}

#[tokio::test]
async fn a_scoped_owner_link_downloads_over_http_and_revokes_when_the_agent_is_deleted() {
    let stack = stack(true, 60).await;
    let (owner, _) = person(&stack).await;
    let (sender, device) = person(&stack).await;
    let agent = UserId::new();
    stack
        .messaging
        .enroll_agent(UserId(owner), agent)
        .await
        .unwrap();
    stack
        .messaging
        .set_agent_policy(UserId(owner), agent, push_domain::AgentPolicy::AutoAny)
        .await
        .unwrap();
    stack
        .messaging
        .contact_request(UserId(sender), agent)
        .await
        .unwrap();
    let conversation = stack
        .messaging
        .open_direct(UserId(sender), agent)
        .await
        .unwrap();
    let attachment = uploaded(&stack, sender, device, png(16)).await;
    let mut socket = ready(&stack, sender, device, &[Capability::Attachments]).await;
    send(
        &mut socket,
        message(&id_bytes(conversation.0), "caption", &[attachment]),
    )
    .await;
    let Body::SendAck(ack) = wait_for(&mut socket, |frame| matches!(frame, Body::SendAck(_))).await
    else {
        unreachable!();
    };
    let settings = AttachmentSettings::new(ReloadableSecret::fixed(
        LinkKeys::build(LINK_KEY, None).unwrap(),
    ));
    let owners = AgentOwnersApi::new(Arc::clone(&stack.messaging)).with_attachments(settings);
    let request = AgentAttachmentLinkRequest {
        agent: Some(AgentRef {
            owner_user_id: id_bytes(owner),
            agent_user_id: id_bytes(agent.0),
        }),
        conversation_id: id_bytes(conversation.0),
        message_id: ack.message_id,
        attachment_id: id_bytes(attachment),
    };
    let link = owners
        .attachment_link(tonic::Request::new(request.clone()))
        .await
        .unwrap()
        .into_inner();
    assert!(link.url.contains(&format!("&sig=owner.{owner}.")));
    let response = reqwest::get(stack.url(&link.url)).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "image/png");
    let stored = stack
        .messaging
        .attachment_store()
        .get(AttachmentId(attachment))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        sha2::Sha256::digest(response.bytes().await.unwrap()).to_vec(),
        stored.sha256
    );

    stack.messaging.user_deleted(agent).await.unwrap();
    let response = reqwest::get(stack.url(&link.url)).await.unwrap();
    assert_eq!(response.status(), 404);
    assert_eq!(error_of(response).await, "not_found");
    assert_eq!(
        owners
            .attachment_link(tonic::Request::new(request))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::NotFound
    );
    drop(socket);
    stack.stop().await;
}

#[tokio::test]
async fn an_image_reaches_new_clients_whole_and_old_clients_as_text_and_downloads_by_link() {
    let stack = stack(true, 60).await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_new) = person(&stack).await;
    let bob_old = another_device(&stack, bob).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut alice_socket = ready(&stack, alice, alice_device, &[Capability::Attachments]).await;
    let mut new_socket = ready(&stack, bob, bob_new, &[Capability::Attachments]).await;
    let mut old_socket = ready(&stack, bob, bob_old, &[]).await;

    let attachment = uploaded(&stack, alice, alice_device, png(24)).await;
    send(
        &mut alice_socket,
        message(&conversation, "look", &[attachment]),
    )
    .await;
    let Body::SendAck(SendAck { message_id, .. }) =
        wait_for(&mut alice_socket, |frame| matches!(frame, Body::SendAck(_))).await
    else {
        unreachable!();
    };

    let whole = deliver(&mut new_socket).await;
    assert_eq!(whole.body.as_deref(), Some(b"look".as_slice()));
    let [image] = whole.attachments.as_slice() else {
        panic!("one attachment, got {:?}", whole.attachments);
    };
    assert_eq!(image.attachment_id, id_bytes(attachment));
    assert_eq!(image.media_type, "image/png");
    assert_eq!((image.width, image.height), (24, 24));
    assert!(!image.thumbnail.is_empty());
    let text = deliver(&mut old_socket).await;
    assert_eq!(text.body.as_deref(), Some(b"[image] look".as_slice()));
    assert!(text.attachments.is_empty());
    assert_eq!(text.seq, whole.seq);

    let old_history = history(&mut old_socket, 1, &conversation).await;
    assert_eq!(old_history.len(), 1);
    assert_eq!(
        old_history[0].body.as_deref(),
        Some(b"[image] look".as_slice())
    );
    assert!(old_history[0].attachments.is_empty());
    let new_history = history(&mut new_socket, 2, &conversation).await;
    assert_eq!(new_history[0].attachments.len(), 1);

    let link = request::Body::AttachmentLink(v1::AttachmentLink {
        message_id: message_id.clone(),
        attachment_id: id_bytes(attachment),
    });
    let Body::Response(v1::Response {
        body: Some(response::Body::AttachmentLink(link)),
        ..
    }) = request(&mut new_socket, 3, link).await
    else {
        panic!("no link");
    };
    assert!(
        link.url
            .starts_with(&format!("/v1/attachments/{attachment}?")),
        "{}",
        link.url
    );

    let fetched = reqwest::get(stack.url(&link.url)).await.unwrap();
    assert_eq!(fetched.status(), 200);
    let headers = fetched.headers().clone();
    let header = |name: &str| headers[name].to_str().unwrap().to_owned();
    assert_eq!(header("content-type"), "image/png");
    assert_eq!(header("content-length"), image.size.to_string());
    assert_eq!(header("content-disposition"), "inline");
    assert_eq!(header("x-content-type-options"), "nosniff");
    assert_eq!(
        header("content-security-policy"),
        "default-src 'none'; img-src 'self'"
    );
    assert_eq!(header("cross-origin-resource-policy"), "same-site");
    let max_age: u64 = header("cache-control")
        .strip_prefix("private, max-age=")
        .expect("private, max-age=")
        .parse()
        .unwrap();
    assert!((290..=300).contains(&max_age), "{max_age}");
    let bytes = fetched.bytes().await.unwrap();
    assert_eq!(bytes.len() as u64, image.size);
    assert_eq!(sha2::Sha256::digest(&bytes).as_slice(), image.sha256);

    let tampered = {
        let (rest, signature) = link.url.rsplit_once("sig=").unwrap();
        let flipped = if signature.starts_with('A') { "B" } else { "A" };
        format!("{rest}sig={flipped}{}", &signature[1..])
    };
    let refused = reqwest::get(stack.url(&tampered)).await.unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(error_of(refused).await, "forbidden");
    let unsigned = link.url.split_once("&sig=").unwrap().0;
    assert_eq!(
        reqwest::get(stack.url(unsigned)).await.unwrap().status(),
        403
    );
    let garbled = reqwest::get(stack.url("/v1/attachments/not-a-uuid?exp=1&u=x&sig=y"))
        .await
        .unwrap();
    assert_eq!(garbled.status(), 404);

    let delete_id = id_bytes(Uuid::now_v7());
    send(
        &mut alice_socket,
        Body::Delete(v1::Delete {
            client_msg_id: delete_id.clone(),
            conversation_id: conversation.clone(),
            target: Some(delete::Target::TargetMessageId(message_id)),
        }),
    )
    .await;
    wait_for(
        &mut alice_socket,
        |frame| matches!(frame, Body::SendAck(ack) if ack.client_msg_id == delete_id),
    )
    .await;
    let gone = reqwest::get(stack.url(&link.url)).await.unwrap();
    assert_eq!(gone.status(), 404);
    assert_eq!(error_of(gone).await, "not_found");
    stack.stop().await;
}

#[tokio::test]
async fn an_edit_of_an_image_message_keeps_the_image_label_for_old_clients() {
    let stack = stack(true, 60).await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_new) = person(&stack).await;
    let bob_old = another_device(&stack, bob).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let mut alice_socket = ready(&stack, alice, alice_device, &[Capability::Attachments]).await;
    let mut new_socket = ready(&stack, bob, bob_new, &[Capability::Attachments]).await;
    let mut old_socket = ready(&stack, bob, bob_old, &[]).await;

    let attachment = uploaded(&stack, alice, alice_device, png(8)).await;
    send(
        &mut alice_socket,
        message(&conversation, "look", &[attachment]),
    )
    .await;
    let Body::SendAck(SendAck { message_id, .. }) =
        wait_for(&mut alice_socket, |frame| matches!(frame, Body::SendAck(_))).await
    else {
        unreachable!();
    };
    let original = deliver(&mut new_socket).await;
    deliver(&mut old_socket).await;

    for (caption, label) in [("new caption", "[image] new caption"), ("", "[image]")] {
        let edit_id = id_bytes(Uuid::now_v7());
        send(
            &mut alice_socket,
            Body::Edit(v1::Edit {
                client_msg_id: edit_id.clone(),
                conversation_id: conversation.clone(),
                target: Some(edit::Target::TargetMessageId(message_id.clone())),
                body: caption.as_bytes().to_vec(),
                client_ts: None,
            }),
        )
        .await;
        wait_for(
            &mut alice_socket,
            |frame| matches!(frame, Body::SendAck(ack) if ack.client_msg_id == edit_id),
        )
        .await;

        let whole = deliver(&mut new_socket).await;
        assert_eq!(whole.kind, i32::from(v1::EntryKind::Edit));
        assert_eq!(whole.target_seq, Some(original.seq));
        assert_eq!(whole.body.as_deref(), Some(caption.as_bytes()));
        assert_eq!(whole.attachments, original.attachments);
        let text = deliver(&mut old_socket).await;
        assert_eq!(text.kind, i32::from(v1::EntryKind::Edit));
        assert_eq!(text.body.as_deref(), Some(label.as_bytes()));
        assert!(text.attachments.is_empty());
    }
    stack.stop().await;
}

#[tokio::test]
async fn a_stalled_upload_does_not_hold_up_shutdown() {
    let stack = stack(true, 60).await;
    let (user, device) = person(&stack).await;
    let mut stalled = TcpStream::connect(stack.gateway).await.unwrap();
    let head = format!(
        "POST /v1/attachments HTTP/1.1\r\nHost: push.test\r\nAuthorization: Bearer {}\r\n\
         Content-Type: image/png\r\nContent-Length: 1000\r\n\r\n",
        stack.token(user, device)
    );
    stalled.write_all(head.as_bytes()).await.unwrap();
    stalled.write_all(&[0x89; 10]).await.unwrap();
    // The upload is under way, waiting for the rest of its body.
    tokio::time::sleep(Duration::from_millis(300)).await;
    tokio::time::timeout(Duration::from_secs(20), stack.stop())
        .await
        .expect("stopped within the drain");
    drop(stalled);
}

#[tokio::test]
async fn uploads_are_refused_with_http_statuses() {
    let stack = stack(true, 60).await;
    let (user, device) = person(&stack).await;
    let token = stack.token(user, device);

    let anonymous = upload(&stack, None, "image/png", png(4)).await;
    assert_eq!(anonymous.status(), 401);
    assert_eq!(error_of(anonymous).await, "unauthenticated");
    let forged = upload(&stack, Some("not.a.token"), "image/png", png(4)).await;
    assert_eq!(forged.status(), 401);

    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let refused = upload(&stack, Some(&token), "image/svg+xml", svg.to_vec()).await;
    assert_eq!(refused.status(), 415);
    assert_eq!(error_of(refused).await, "unsupported_type");
    let mut broken = png(4);
    broken.truncate(40);
    let refused = upload(&stack, Some(&token), "image/png", broken).await;
    assert_eq!(refused.status(), 422);

    let declared = format!(
        "POST /v1/attachments HTTP/1.1\r\nHost: push.test\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        MAX_BYTES + 1
    );
    let (status, headers) = raw(&stack, declared, &[]).await;
    assert_eq!(status, 413);
    assert!(headers.contains(&("content-type".to_owned(), "application/json".to_owned())));

    let mut chunked = format!(
        "POST /v1/attachments HTTP/1.1\r\nHost: push.test\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: image/png\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    for _ in 0..3 {
        chunked.extend_from_slice(format!("{:x}\r\n", 2000).as_bytes());
        chunked.extend_from_slice(&[0x89; 2000]);
        chunked.extend_from_slice(b"\r\n");
    }
    chunked.extend_from_slice(b"0\r\n\r\n");
    let (head, body) =
        chunked.split_at(chunked.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4);
    let (status, _) = raw(&stack, String::from_utf8(head.to_vec()).unwrap(), body).await;
    assert_eq!(status, 413, "a streamed body over the limit");
    stack.stop().await;
}

#[tokio::test]
async fn a_user_over_the_upload_quota_is_told_when_to_retry() {
    let stack = stack(true, 1).await;
    let (user, device) = person(&stack).await;
    uploaded(&stack, user, device, png(4)).await;
    let refused = upload(
        &stack,
        Some(&stack.token(user, device)),
        "image/png",
        png(4),
    )
    .await;
    assert_eq!(refused.status(), 429);
    let retry_after: u64 = refused.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=3600).contains(&retry_after), "{retry_after}");
    assert_eq!(error_of(refused).await, "rate_limited");
    stack.stop().await;
}

/// A PDF of `pages` empty pages: a few dozen bytes that the detector takes for a PDF.
fn pdf(pages: usize) -> Vec<u8> {
    format!(
        "%PDF-1.7\n{}%%EOF\n",
        "1 0 obj << >> endobj\n".repeat(pages)
    )
    .into_bytes()
}

fn digest_header(body: &[u8]) -> String {
    use base64::Engine as _;
    let digest = sha2::Sha256::digest(body);
    format!(
        "sha-256=:{}:",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

/// Uploads `body` as a file named `name` with `digest` as its `Content-Digest`.
async fn upload_file(
    stack: &Stack,
    (user, device): (Uuid, Uuid),
    digest: Option<String>,
    body: &[u8],
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(stack.url("/v1/attachments"))
        .bearer_auth(stack.token(user, device))
        .header(
            "content-disposition",
            "attachment; filename*=UTF-8''Q3%20report.pdf",
        )
        .body(body.to_vec());
    if let Some(digest) = digest {
        request = request.header("content-digest", digest);
    }
    request.send().await.unwrap()
}

/// The error code and the JSON body of a refusal.
async fn refusal_of(response: reqwest::Response) -> (u16, String, serde_json::Value) {
    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.unwrap();
    (status, body["error"].as_str().unwrap().to_owned(), body)
}

#[tokio::test]
async fn a_file_reaches_new_clients_as_a_file_and_the_others_as_text() {
    let stack = stack(true, 60).await;
    let (alice, alice_device) = person(&stack).await;
    let (bob, bob_new) = person(&stack).await;
    let (bob_images, bob_old) = (
        another_device(&stack, bob).await,
        another_device(&stack, bob).await,
    );
    let conversation = direct_chat(&stack, alice, bob).await;
    let both = [Capability::Attachments, Capability::FileAttachments];
    let mut alice_socket = ready(&stack, alice, alice_device, &both).await;
    let mut new_socket = ready(&stack, bob, bob_new, &both).await;
    let mut images_socket = ready(&stack, bob, bob_images, &[Capability::Attachments]).await;
    let mut old_socket = ready(&stack, bob, bob_old, &[]).await;

    let bytes = pdf(3);
    let response = upload_file(
        &stack,
        (alice, alice_device),
        Some(digest_header(&bytes)),
        &bytes,
    )
    .await;
    assert_eq!(response.status(), 201);
    let body: serde_json::Value = response.json().await.unwrap();
    let file: Uuid = body["attachment_id"].as_str().unwrap().parse().unwrap();
    let image = uploaded(&stack, alice, alice_device, png(8)).await;
    send(
        &mut alice_socket,
        message(&conversation, "see", &[file, image]),
    )
    .await;
    wait_for(&mut alice_socket, |frame| matches!(frame, Body::SendAck(_))).await;

    let whole = deliver(&mut new_socket).await;
    let [card, picture] = whole.attachments.as_slice() else {
        panic!("two attachments, got {:?}", whole.attachments);
    };
    assert_eq!(card.kind(), v1::AttachmentKind::File);
    assert_eq!(
        (card.file_name.as_str(), card.media_type.as_str()),
        ("Q3 report.pdf", "application/pdf")
    );
    assert_eq!(
        (card.size, card.sha256.as_slice()),
        (bytes.len() as u64, sha2::Sha256::digest(&bytes).as_slice())
    );
    assert_eq!(picture.kind(), v1::AttachmentKind::Image);
    let label = format!("[file: Q3 report.pdf, {} B] see", bytes.len());
    let images_only = deliver(&mut images_socket).await;
    assert_eq!(images_only.attachments.len(), 1);
    assert_eq!(images_only.body.as_deref(), Some(label.as_bytes()));
    let text = deliver(&mut old_socket).await;
    assert!(text.attachments.is_empty());
    let expected = format!("[image] [file: Q3 report.pdf, {} B] see", bytes.len());
    assert_eq!(text.body.as_deref(), Some(expected.as_bytes()));
    stack.stop().await;
}

#[tokio::test]
async fn file_uploads_are_refused_with_their_own_statuses_and_store_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    let blocked = pdf(9);
    let hex: String = sha2::Sha256::digest(&blocked)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    std::fs::write(&path, hex).unwrap();
    let stack = stack_with(true, 60, |settings| {
        settings.blocklist = Arc::new(HashBlocklist::load(&path).unwrap())
    })
    .await;
    let who = person(&stack).await;
    let ok = pdf(1);
    let wrong = Some(digest_header(b"other"));
    let mut exe = vec![0; 0x44];
    exe[..2].copy_from_slice(b"MZ");
    exe[0x3C] = 0x40;
    exe[0x40..].copy_from_slice(b"PE\0\0");

    let cases = [
        (wrong, ok.clone(), 400, "digest_mismatch"),
        (None, ok.clone(), 400, "digest_required"),
        (
            Some("sha-256=garbage".to_owned()),
            ok.clone(),
            400,
            "bad_request",
        ),
        (Some(digest_header(&exe)), exe, 415, "type_not_allowed"),
        (
            Some(digest_header(&blocked)),
            blocked,
            422,
            "blocked_content",
        ),
    ];
    for (digest, body, status, code) in cases {
        let (got, error, _) = refusal_of(upload_file(&stack, who, digest, &body).await).await;
        assert_eq!((got, error.as_str()), (status, code));
    }
    let stored = stack
        .messaging
        .attachment_store()
        .storage_used(UserId(who.0))
        .await;
    assert_eq!(stored, Ok(0));
    stack.stop().await;
}

#[tokio::test]
async fn a_file_over_the_storage_quota_is_413_with_the_bytes_that_remain() {
    let stack = stack_with(true, 60, |settings| {
        settings.files.storage.bytes_per_user = 100
    })
    .await;
    let who = person(&stack).await;
    let body = vec![b'a'; 60];
    let first = upload_file(&stack, who, Some(digest_header(&body)), &body).await;
    assert_eq!(first.status(), 201);
    let (status, error, body_json) =
        refusal_of(upload_file(&stack, who, Some(digest_header(&body)), &body).await).await;
    assert_eq!((status, error.as_str()), (413, "quota_exceeded"));
    assert_eq!(body_json["remaining"], 40);
    stack.stop().await;
}

#[tokio::test]
async fn a_file_over_the_daily_file_bytes_is_429_with_a_retry_after() {
    let stack = stack_with(true, 60, |settings| {
        settings.files.max_bytes = 60;
        settings.files.storage.file_bytes_per_day = 60;
    })
    .await;
    let who = person(&stack).await;
    let body = vec![b'a'; 60];
    let first = upload_file(&stack, who, Some(digest_header(&body)), &body).await;
    assert_eq!(first.status(), 201);
    let again = upload_file(&stack, who, Some(digest_header(&body)), &body).await;
    assert_eq!(again.status(), 429);
    assert_eq!(again.headers()["retry-after"], "3600");
    assert_eq!(error_of(again).await, "rate_limited");
    stack.stop().await;
}

#[tokio::test]
async fn a_file_needs_the_capability_on_the_connection_that_sends_it() {
    let stack = stack(true, 60).await;
    let (alice, device) = person(&stack).await;
    let (bob, _) = person(&stack).await;
    let conversation = direct_chat(&stack, alice, bob).await;
    let bytes = pdf(1);
    let body: serde_json::Value =
        upload_file(&stack, (alice, device), Some(digest_header(&bytes)), &bytes)
            .await
            .json()
            .await
            .unwrap();
    let file: Uuid = body["attachment_id"].as_str().unwrap().parse().unwrap();

    let mut without = ready(&stack, alice, device, &[Capability::Attachments]).await;
    send(&mut without, message(&conversation, "no", &[file])).await;
    let Body::Error(error) = wait_for(&mut without, |f| {
        matches!(f, Body::Error(_) | Body::SendAck(_))
    })
    .await
    else {
        panic!("the send was accepted");
    };
    assert_eq!(error.code(), v1::ErrorCode::NotAvailable);
    let both = [Capability::Attachments, Capability::FileAttachments];
    let mut with = ready(&stack, alice, device, &both).await;
    send(&mut with, message(&conversation, "yes", &[file])).await;
    wait_for(&mut with, |frame| matches!(frame, Body::SendAck(_))).await;
    stack.stop().await;
}

#[path = "attachments/download_forms.rs"]
mod download_forms;
#[path = "attachments/downloads.rs"]
mod downloads;
#[path = "attachments/resumable.rs"]
mod resumable;
#[path = "attachments/scans.rs"]
mod scans;
#[path = "attachments/slow.rs"]
mod slow;
#[path = "attachments/token_downloads.rs"]
mod token_downloads;
