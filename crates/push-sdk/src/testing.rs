//! Test doubles: a gateway driven frame by frame and auth-svc answering with counters, for
//! the SDK's own tests; and [`AutoGateway`], a gateway that answers by itself, for the
//! bindings' tests (feature `testing`, never in an app).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{delete, patch, post};
use futures_util::{SinkExt, StreamExt};
use push_domain::{ConversationId, DeviceId, MAX_PRESENCE_BATCH, UserId};
use push_proto::v1::frame::Body;
use push_proto::v1::{
    ContactList, ContentType, ConversationList, Deliver, DirectOpened, EntryKind, ErrorCode, Pong,
    Presence, PresenceList, PresenceSharing, PresenceState, Ready, Request, Response, SendAck,
    request, response,
};
use push_proto::{decode_frame, encode_frame};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::{WebSocketStream, accept_async};
use uuid::Uuid;

mod audit;

pub use audit::AUDIT_RETENTION_DAYS;

pub type Server = WebSocketStream<TcpStream>;

/// A gateway the test drives frame by frame: each accepted connection is handed over.
pub struct FakeGateway {
    pub url: String,
    connections: mpsc::UnboundedReceiver<Server>,
}

impl FakeGateway {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1/socket", listener.local_addr().unwrap());
        let (sender, connections) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if let Ok(socket) = accept_async(stream).await {
                    let _ = sender.send(socket);
                }
            }
        });
        Self { url, connections }
    }

    pub async fn next(&mut self) -> Server {
        timeout(Duration::from_secs(10), self.connections.recv())
            .await
            .expect("a connection within 10 s")
            .unwrap()
    }

    /// No connection comes within `wait`.
    pub async fn quiet(&mut self, wait: Duration) {
        assert!(timeout(wait, self.connections.recv()).await.is_err());
    }
}

/// The next frame from the client.
pub async fn recv(socket: &mut Server) -> Body {
    loop {
        let message = timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("a frame within 10 s")
            .unwrap()
            .unwrap();
        if let Message::Binary(bytes) = message {
            return decode_frame(&bytes).unwrap();
        }
    }
}

/// The next frame `wanted` accepts, skipping the others.
pub async fn recv_until(socket: &mut Server, wanted: impl Fn(&Body) -> bool) -> Body {
    loop {
        let body = recv(socket).await;
        if wanted(&body) {
            return body;
        }
    }
}

pub async fn send(socket: &mut Server, body: Body) {
    socket
        .send(Message::Binary(encode_frame(body).into()))
        .await
        .unwrap();
}

/// Like [`send`], but false instead of a panic once the connection is gone.
pub async fn try_send(socket: &mut Server, body: Body) -> bool {
    socket
        .send(Message::Binary(encode_frame(body).into()))
        .await
        .is_ok()
}

pub async fn close(socket: &mut Server, code: u16) {
    let frame = CloseFrame {
        code: CloseCode::from(code),
        reason: "".into(),
    };
    let _ = socket.close(Some(frame)).await;
}

/// auth-svc for one user and device: sign-in, registration, refresh (answering
/// `access-N`) and revocation, each counted.
pub struct FakeAuth {
    pub url: String,
    pub user: UserId,
    pub device: DeviceId,
    /// Who the tokens it issues name from now on; starts as `user` and `device`.
    pub identity: Arc<Mutex<(UserId, DeviceId)>>,
    pub registrations: Arc<AtomicUsize>,
    pub refreshes: Arc<AtomicUsize>,
    pub device_logins: Arc<AtomicUsize>,
    pub revocations: Arc<AtomicUsize>,
    /// How long a refresh takes after auth-svc counted (and rotated) it.
    pub refresh_delay_ms: Arc<AtomicU64>,
    /// Revocations fail with 500 while set.
    pub fail_revocations: Arc<AtomicBool>,
    /// The next registration answers `device_not_found`, as for a revoked device's id.
    pub spend_next_registration: Arc<AtomicBool>,
    /// The `registration_id` of every registration, in order.
    pub registration_ids: Arc<Mutex<Vec<String>>>,
    /// Sign-ups answered.
    pub signups: Arc<AtomicUsize>,
    /// Every `POST /v1/auth/entra` body, in order.
    pub entra_bodies: Arc<Mutex<Vec<Value>>>,
    /// Every `POST /v1/auth/agent-key` body, in order.
    pub agent_key_bodies: Arc<Mutex<Vec<Value>>>,
    /// The `jti` of every agent-key assertion accepted, in order; a second use is
    /// refused with `token_invalid`.
    pub agent_key_jtis: Arc<Mutex<Vec<String>>>,
}

/// The enrollment code [`FakeAuth`] refuses with `enrollment_invalid`; it accepts any other.
pub const BAD_ENROLLMENT_CODE: &str = "BADCODE";

/// The claims of an agent-key assertion, read without checking its signature.
fn assertion_claims(token: &str) -> Option<Value> {
    use base64::Engine;

    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn refusal(status: StatusCode, code: &str, message: &str) -> axum::response::Response {
    let error = json!({"error": {"code": code, "message": message, "retryable": false}});
    (status, Json(error)).into_response()
}

/// The password [`FakeAuth`] refuses with `invalid_credentials`; it accepts any other.
pub const WRONG_PASSWORD: &str = "wrong password";

/// The Entra ID token [`FakeAuth`] refuses with `entra_token_invalid`; it accepts any other.
pub const WRONG_ENTRA_TOKEN: &str = "refused-entra-token";

/// The handle [`FakeAuth`] refuses with `handle_taken`; it accepts any other.
pub const TAKEN_HANDLE: &str = "taken";

impl FakeAuth {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (user, device) = (UserId::new(), DeviceId::new());
        let registrations = Arc::new(AtomicUsize::new(0));
        let refreshes = Arc::new(AtomicUsize::new(0));
        let device_logins = Arc::new(AtomicUsize::new(0));
        let revocations = Arc::new(AtomicUsize::new(0));
        let refresh_delay_ms = Arc::new(AtomicU64::new(0));
        let fail_revocations = Arc::new(AtomicBool::new(false));
        let spend_next_registration = Arc::new(AtomicBool::new(false));
        let registration_ids = Arc::new(Mutex::new(Vec::new()));
        let signups = Arc::new(AtomicUsize::new(0));
        let signed_up = signups.clone();
        let entra_bodies = Arc::new(Mutex::new(Vec::new()));
        let bodies = entra_bodies.clone();
        let identity = Arc::new(Mutex::new((user, device)));
        let current = identity.clone();
        let tokens = move |n: usize| {
            let (user, device) = *current.lock().unwrap();
            json!({
                "user_id": user,
                "device_id": device,
                "access_token": format!("access-{n}"),
                "expires_in_s": 900,
                "refresh_token": format!("refresh-{n}"),
            })
        };
        let (logins, registered, refreshed, revoked, delay) = (
            device_logins.clone(),
            registrations.clone(),
            refreshes.clone(),
            revocations.clone(),
            refresh_delay_ms.clone(),
        );
        let (fail, spend, ids) = (
            fail_revocations.clone(),
            spend_next_registration.clone(),
            registration_ids.clone(),
        );
        let (login_tokens, device_tokens, entra_tokens, agent_tokens, refresh_tokens) = (
            tokens.clone(),
            tokens.clone(),
            tokens.clone(),
            tokens.clone(),
            tokens,
        );
        let agent_key_bodies = Arc::new(Mutex::new(Vec::new()));
        let agent_key_jtis = Arc::new(Mutex::new(Vec::new()));
        let (agent_bodies, agent_jtis, agent_identity, audience) = (
            agent_key_bodies.clone(),
            agent_key_jtis.clone(),
            identity.clone(),
            url.clone(),
        );
        let router = Router::new()
            .route(
                "/v1/auth/login",
                post(move |Json(body): Json<Value>| {
                    let (logins, tokens) = (logins.clone(), login_tokens.clone());
                    async move {
                        if body["password"] == WRONG_PASSWORD {
                            let error = json!({"error": {"code": "invalid_credentials", "message": "wrong email or password", "retryable": false}});
                            return (StatusCode::UNAUTHORIZED, Json(error)).into_response();
                        }
                        if body.get("device_id").is_some() {
                            let n = logins.fetch_add(1, Ordering::SeqCst) + 100;
                            Json(tokens(n)).into_response()
                        } else {
                            Json(json!({"registration_token": "registration", "expires_in_s": 300}))
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/v1/auth/entra",
                post(move |Json(body): Json<Value>| {
                    let (bodies, tokens) = (bodies.clone(), entra_tokens.clone());
                    async move {
                        bodies.lock().unwrap().push(body.clone());
                        if body["token"] == WRONG_ENTRA_TOKEN {
                            let error = json!({"error": {"code": "entra_token_invalid", "message": "the Microsoft Entra ID token is not accepted", "retryable": false}});
                            return (StatusCode::UNAUTHORIZED, Json(error)).into_response();
                        }
                        if body.get("device_id").is_some() {
                            Json(tokens(200)).into_response()
                        } else {
                            Json(json!({"registration_token": "registration", "expires_in_s": 300}))
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/v1/auth/agent-key",
                post(move |Json(body): Json<Value>| {
                    let (bodies, jtis) = (agent_bodies.clone(), agent_jtis.clone());
                    let (identity, audience) = (agent_identity.clone(), audience.clone());
                    let tokens = agent_tokens.clone();
                    async move {
                        bodies.lock().unwrap().push(body.clone());
                        let refused = || {
                            refusal(
                                StatusCode::UNAUTHORIZED,
                                "token_invalid",
                                "the agent-key assertion is not accepted",
                            )
                        };
                        let Some(claims) = body["token"].as_str().and_then(assertion_claims)
                        else {
                            return refused();
                        };
                        let lifetime = claims["exp"].as_i64().zip(claims["iat"].as_i64());
                        let Some(jti) = claims["jti"].as_str() else {
                            return refused();
                        };
                        if claims["aud"] != audience.as_str()
                            || !lifetime.is_some_and(|(exp, iat)| iat < exp && exp - iat <= 300)
                        {
                            return refused();
                        }
                        {
                            let mut jtis = jtis.lock().unwrap();
                            if jtis.iter().any(|used| used == jti) {
                                return refused();
                            }
                            jtis.push(jti.to_owned());
                        }
                        if body["enrollment_code"] == BAD_ENROLLMENT_CODE {
                            return refusal(
                                StatusCode::BAD_REQUEST,
                                "enrollment_invalid",
                                "the enrollment code is wrong, expired or spent",
                            );
                        }
                        if let Some(device) = body.get("device_id") {
                            let (_, active) = *identity.lock().unwrap();
                            if *device != json!(active) {
                                return refusal(
                                    StatusCode::NOT_FOUND,
                                    "device_not_found",
                                    "no such device",
                                );
                            }
                            return Json(tokens(300)).into_response();
                        }
                        let (user, _) = *identity.lock().unwrap();
                        Json(json!({"user_id": user, "registration_token": "registration", "expires_in_s": 300}))
                            .into_response()
                    }
                }),
            )
            .route(
                "/v1/devices",
                post(move |Json(body): Json<Value>| {
                    let (registered, spend, ids) = (registered.clone(), spend.clone(), ids.clone());
                    let tokens = device_tokens.clone();
                    async move {
                        let id = body["registration_id"].as_str().expect("a registration_id");
                        ids.lock().unwrap().push(id.to_owned());
                        if spend.swap(false, Ordering::SeqCst) {
                            let error = json!({"error": {"code": "device_not_found", "message": "no such device", "retryable": false}});
                            return (StatusCode::NOT_FOUND, Json(error)).into_response();
                        }
                        registered.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::CREATED, Json(tokens(0))).into_response()
                    }
                }),
            )
            .route("/v1/agents", axum::routing::get(|| async {
                Json(json!({"agents": [], "limit": 2}))
            }))
            .route(
                "/v1/devices/{id}",
                delete(move || {
                    let (revoked, fail) = (revoked.clone(), fail.clone());
                    async move {
                        if fail.load(Ordering::SeqCst) {
                            return StatusCode::INTERNAL_SERVER_ERROR;
                        }
                        revoked.fetch_add(1, Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/v1/auth/refresh",
                post(move || {
                    let (refreshed, delay) = (refreshed.clone(), delay.clone());
                    let tokens = refresh_tokens.clone();
                    async move {
                        let n = refreshed.fetch_add(1, Ordering::SeqCst) + 1;
                        let delay = Duration::from_millis(delay.load(Ordering::SeqCst));
                        tokio::time::sleep(delay).await;
                        Json(tokens(n))
                    }
                }),
            )
            .route(
                "/v1/auth/signup",
                post(move || {
                    let signed_up = signed_up.clone();
                    async move {
                        signed_up.fetch_add(1, Ordering::SeqCst);
                        StatusCode::ACCEPTED
                    }
                }),
            )
            .route("/v1/auth/verify/resend", post(|| async { StatusCode::ACCEPTED }))
            .route("/v1/auth/password/forgot", post(|| async { StatusCode::ACCEPTED }));
        let current_user = identity.clone();
        let router = router.route(
            "/v1/users/me",
            patch(move |Json(body): Json<Value>| {
                let current_user = current_user.clone();
                async move {
                    if body["handle"] == TAKEN_HANDLE {
                        let error = json!({"error": {"code": "handle_taken", "message": "this handle is taken", "retryable": false}});
                        return (StatusCode::CONFLICT, Json(error)).into_response();
                    }
                    let (user, _) = *current_user.lock().unwrap();
                    Json(json!({
                        "user_id": user,
                        "handle": body["handle"].as_str().unwrap_or("alice"),
                        "display_name": body["display_name"].as_str().unwrap_or("Alice"),
                        "email": null,
                    }))
                    .into_response()
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            url,
            user,
            device,
            identity,
            registrations,
            refreshes,
            device_logins,
            revocations,
            refresh_delay_ms,
            fail_revocations,
            spend_next_registration,
            registration_ids,
            signups,
            entra_bodies,
            agent_key_bodies,
            agent_key_jtis,
        }
    }
}

/// The invite code [`AutoGateway`] answers `invite_not_found` for; it redeems any other.
pub const UNKNOWN_INVITE: &str = "NOSUCHCODE";

/// The thumbnail [`AutoGateway`] gives every attachment.
pub const FAKE_THUMBNAIL: &[u8] = b"RIFF\x0c\0\0\0WEBPfake";

/// A gateway that answers by itself, for tests that drive the SDK from outside Rust (the
/// bindings'): `Identify` gets `Ready` for the identity [`FakeAuth`] issues, `Ping` gets
/// `Pong`, every send, edit and delete is stored with the next `seq` of its conversation
/// (a send again with the same `client_msg_id` gets its first `SendAck`), and every text
/// message or card sent is answered by the peer with the same content, delivered next
/// (answers are not echoed).
/// `OpenDirect`, `CreateInvite`, `RedeemInvite`, `FetchHistory` and the listings are
/// answered; so are `GetPresence` (every user offline, last seen this minute; unknown while
/// sharing is off) and `SetPresenceSharing` (on until switched off, per gateway). Audit is
/// off until [`AutoGateway::audit_on`]; `PreviewInvite` and `SetAuditOptOut` are answered
/// as `testing/audit.rs` says. Activity
/// frames are taken silently. Any other request is refused with `rejected`.
///
/// Image attachments ([`FakeAttachments`]) are served on the socket's listener, as the
/// gateway does: `POST /v1/attachments`, `GET /v1/attachments/{id}` and `AttachmentLink`;
/// `Ready` offers them to a client that lists them. A send with images is delivered back
/// to its sender too, with each attachment's metadata and [`FAKE_THUMBNAIL`].
pub struct AutoGateway {
    pub url: String,
    pub attachments: Arc<FakeAttachments>,
    log: Arc<Mutex<Log>>,
}

/// The attachments side of [`AutoGateway`], with its counters and the faults a test asks
/// for. The `*_next` counters each apply to that many requests, then stop.
#[derive(Default)]
pub struct FakeAttachments {
    /// Attachments are off: `Ready` never offers them.
    pub disabled: AtomicBool,
    /// Uploads stored.
    pub uploads: AtomicUsize,
    /// Downloads answered with the image.
    pub downloads: AtomicUsize,
    /// `AttachmentLink` requests answered.
    pub links: AtomicUsize,
    /// Sends taken and dropped without an answer, as if lost on the way.
    pub lose_sends_next: AtomicUsize,
    /// Sends stored but not acknowledged, as if the connection dropped before the ack.
    pub drop_acks_next: AtomicUsize,
    /// Sends with attachments refused with `invalid` `expired`.
    pub expire_sends_next: AtomicUsize,
    pub send_failures: Mutex<std::collections::VecDeque<(ErrorCode, String)>>,
    /// Downloads answered `403 forbidden`.
    pub forbid_downloads_next: AtomicUsize,
    /// Downloads answered with the image's bytes altered (its last byte flipped).
    pub corrupt_downloads_next: AtomicUsize,
    /// Answers for the next uploads, in order: `(status, error code)`; `Retry-After: 0`.
    pub upload_failures: Mutex<std::collections::VecDeque<(u16, String)>>,
    stored: Mutex<HashMap<Uuid, Upload>>,
}

struct Upload {
    media_type: String,
    bytes: Vec<u8>,
    /// The message that claimed it.
    message: Option<Uuid>,
}

impl FakeAttachments {
    fn attachment(&self, id: Uuid) -> Option<push_proto::v1::Attachment> {
        use sha2::Digest;

        let stored = self.stored.lock().unwrap();
        let upload = stored.get(&id)?;
        Some(push_proto::v1::Attachment {
            attachment_id: id_bytes(id),
            media_type: upload.media_type.clone(),
            size: upload.bytes.len() as u64,
            width: 1,
            height: 1,
            thumbnail: FAKE_THUMBNAIL.to_vec(),
            sha256: sha2::Sha256::digest(&upload.bytes).to_vec(),
        })
    }

    /// Claims the uploads for `message`: `Err` names why one cannot be.
    fn claim(&self, ids: &[Uuid], message: Uuid) -> Result<(), &'static str> {
        let mut stored = self.stored.lock().unwrap();
        for id in ids {
            match stored.get(id) {
                None => return Err("unknown attachment"),
                Some(upload) if upload.message.is_some() => return Err("already used"),
                Some(_) => {}
            }
        }
        for id in ids {
            if let Some(upload) = stored.get_mut(id) {
                upload.message = Some(message);
            }
        }
        Ok(())
    }

    fn take(counter: &AtomicUsize) -> bool {
        let mut current = counter.load(Ordering::SeqCst);
        while current > 0 {
            match counter.compare_exchange(current, current - 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(now) => current = now,
            }
        }
        false
    }
}

#[derive(Default)]
struct Log {
    /// Each conversation's peer and last `seq`.
    conversations: HashMap<ConversationId, (UserId, i64)>,
    presence_hidden: bool,
    audit: audit::FakeAudit,
    /// Every entry, per conversation, oldest first.
    entries: HashMap<ConversationId, Vec<Deliver>>,
    /// The `SendAck` of every stored send, by `client_msg_id`.
    acks: HashMap<Vec<u8>, SendAck>,
}

/// Hands the connections axum serves to it: the HTTP requests of the socket's listener.
struct Handed {
    streams: mpsc::UnboundedReceiver<TcpStream>,
    address: std::net::SocketAddr,
}

impl axum::serve::Listener for Handed {
    type Io = TcpStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.streams.recv().await {
            Some(stream) => (stream, self.address),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.address)
    }
}

/// Whether the connection asks for `/v1/attachments` rather than the socket.
async fn wants_attachments(stream: &TcpStream) -> bool {
    let mut head = [0u8; 32];
    for _ in 0..200 {
        let Ok(read) = stream.peek(&mut head).await else {
            return false;
        };
        let line = &head[..read];
        if let Some(path) = line
            .iter()
            .position(|byte| *byte == b' ')
            .map(|space| &line[space + 1..])
            && (path.len() >= b"/v1/attachments".len() || line.contains(&b'\n'))
        {
            return path.starts_with(b"/v1/attachments");
        }
        if read == 0 {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    false
}

impl AutoGateway {
    pub async fn start(identity: Arc<Mutex<(UserId, DeviceId)>>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let url = format!("ws://{address}/v1/socket");
        let log = Arc::new(Mutex::new(Log::default()));
        let attachments = Arc::new(FakeAttachments::default());
        let (http, streams) = mpsc::unbounded_channel();
        let router = attachment_routes(attachments.clone());
        tokio::spawn(async move {
            let _ = axum::serve(Handed { streams, address }, router).await;
        });
        let (served_log, served) = (log.clone(), attachments.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (identity, log, attachments) =
                    (identity.clone(), served_log.clone(), served.clone());
                let http = http.clone();
                tokio::spawn(async move {
                    if wants_attachments(&stream).await {
                        let _ = http.send(stream);
                    } else if let Ok(socket) = accept_async(stream).await {
                        serve(socket, &identity, &log, &attachments).await;
                    }
                });
            }
        });
        Self {
            url,
            attachments,
            log,
        }
    }

    /// The sends stored, each once.
    pub fn stored_sends(&self) -> usize {
        self.log.lock().unwrap().acks.len()
    }
}

fn attachment_error(status: StatusCode, code: &str) -> axum::response::Response {
    let body = json!({"error": code, "message": format!("the fake refused: {code}")});
    (status, [("retry-after", "0")], Json(body)).into_response()
}

fn attachment_routes(attachments: Arc<FakeAttachments>) -> Router {
    use axum::body::Bytes;
    use axum::extract::Path;
    use axum::http::HeaderMap;
    use axum::routing::get;

    let uploads = attachments.clone();
    Router::new()
        .route(
            "/v1/attachments",
            post(move |headers: HeaderMap, body: Bytes| {
                let attachments = uploads.clone();
                async move {
                    let bearer = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.strip_prefix("Bearer "));
                    if bearer.is_none_or(str::is_empty) {
                        return attachment_error(StatusCode::UNAUTHORIZED, "unauthenticated");
                    }
                    let failure = attachments.upload_failures.lock().unwrap().pop_front();
                    if let Some((status, code)) = failure {
                        let status = StatusCode::from_u16(status).unwrap();
                        return attachment_error(status, &code);
                    }
                    let media_type = headers
                        .get("content-type")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("application/octet-stream")
                        .to_owned();
                    let id = Uuid::now_v7();
                    attachments.stored.lock().unwrap().insert(
                        id,
                        Upload {
                            media_type,
                            bytes: body.to_vec(),
                            message: None,
                        },
                    );
                    attachments.uploads.fetch_add(1, Ordering::SeqCst);
                    let answer = json!({
                        "attachment_id": id,
                        "expires_at": now_us() + 24 * 3_600_000_000,
                    });
                    (StatusCode::CREATED, Json(answer)).into_response()
                }
            }),
        )
        .route(
            "/v1/attachments/{id}",
            get(move |Path(id): Path<String>| {
                let attachments = attachments.clone();
                async move {
                    if FakeAttachments::take(&attachments.forbid_downloads_next) {
                        return attachment_error(StatusCode::FORBIDDEN, "forbidden");
                    }
                    let stored = attachments.stored.lock().unwrap();
                    let upload = Uuid::parse_str(&id)
                        .ok()
                        .and_then(|id| stored.get(&id))
                        .filter(|upload| upload.message.is_some());
                    let Some(upload) = upload else {
                        return attachment_error(StatusCode::NOT_FOUND, "not_found");
                    };
                    attachments.downloads.fetch_add(1, Ordering::SeqCst);
                    let content_type = [("content-type", upload.media_type.clone())];
                    let mut bytes = upload.bytes.clone();
                    if FakeAttachments::take(&attachments.corrupt_downloads_next)
                        && let Some(last) = bytes.last_mut()
                    {
                        *last ^= 0xff;
                    }
                    (StatusCode::OK, content_type, bytes).into_response()
                }
            }),
        )
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
}

fn now_us() -> i64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_micros()).unwrap_or(i64::MAX)
}

fn id_bytes(id: Uuid) -> Vec<u8> {
    id.as_bytes().to_vec()
}

fn conversation_of(bytes: &[u8]) -> ConversationId {
    ConversationId(Uuid::from_slice(bytes).unwrap_or_default())
}

/// The next `seq` of `conversation`, and its peer (a stranger for one never opened).
fn append(log: &Mutex<Log>, conversation: ConversationId) -> (i64, UserId) {
    let mut log = log.lock().unwrap();
    let (peer, seq) = log
        .conversations
        .entry(conversation)
        .or_insert_with(|| (UserId::new(), 0));
    *seq += 1;
    (*seq, *peer)
}

fn ack(client_msg_id: Vec<u8>, seq: i64) -> SendAck {
    SendAck {
        client_msg_id,
        message_id: id_bytes(Uuid::now_v7()),
        seq,
        server_ts: now_us(),
    }
}

fn refusal_of_send(client_msg_id: Vec<u8>, code: ErrorCode, message: &str) -> Body {
    Body::Error(push_proto::v1::Error {
        code: code.into(),
        message: message.to_owned(),
        retryable: false,
        client_msg_id: Some(client_msg_id),
        ..Default::default()
    })
}

/// What a send gets: stored with its echoes, or refused.
fn on_send(
    send: push_proto::v1::Send,
    active: bool,
    me: UserId,
    log: &Mutex<Log>,
    attachments: &FakeAttachments,
) -> Vec<Body> {
    if FakeAttachments::take(&attachments.lose_sends_next) {
        return Vec::new();
    }
    if let Some(first) = log.lock().unwrap().acks.get(&send.client_msg_id) {
        return vec![Body::SendAck(first.clone())];
    }
    let ids: Vec<Uuid> = send
        .attachments
        .iter()
        .map(|reference| Uuid::from_slice(&reference.attachment_id).unwrap_or_default())
        .collect();
    let id = send.client_msg_id.clone();
    let stored_ack = ack(send.client_msg_id.clone(), 0);
    if !ids.is_empty() {
        if !active {
            return vec![refusal_of_send(
                id,
                ErrorCode::NotAvailable,
                "attachments are not available on this connection",
            )];
        }
        if FakeAttachments::take(&attachments.expire_sends_next) {
            return vec![refusal_of_send(id, ErrorCode::Invalid, "expired")];
        }
        if let Some((code, message)) = attachments.send_failures.lock().unwrap().pop_front() {
            return vec![refusal_of_send(id, code, &message)];
        }
        let message = Uuid::from_slice(&stored_ack.message_id).unwrap_or_default();
        if let Err(why) = attachments.claim(&ids, message) {
            return vec![refusal_of_send(id, ErrorCode::Invalid, why)];
        }
    }
    let carried: Vec<_> = ids
        .iter()
        .filter_map(|id| attachments.attachment(*id))
        .collect();
    let conversation = conversation_of(&send.conversation_id);
    let (seq, _) = append(log, conversation);
    let stored_ack = SendAck { seq, ..stored_ack };
    let own = Deliver {
        conversation_id: send.conversation_id.clone(),
        seq,
        message_id: stored_ack.message_id.clone(),
        client_msg_id: send.client_msg_id.clone(),
        kind: EntryKind::Message.into(),
        target_seq: None,
        sender_id: id_bytes(me.0),
        content_type: send.content_type,
        body: Some(send.body.clone()),
        client_ts: send.client_ts,
        server_ts: stored_ack.server_ts,
        edited_at: None,
        edit_seq: None,
        deleted: false,
        answer_seq: None,
        attachments: carried.clone(),
    };
    {
        let mut log = log.lock().unwrap();
        log.acks.insert(id, stored_ack.clone());
        log.entries
            .entry(conversation)
            .or_default()
            .push(own.clone());
    }
    let mut answers = Vec::new();
    if !FakeAttachments::take(&attachments.drop_acks_next) {
        answers.push(Body::SendAck(stored_ack));
    }
    if !carried.is_empty() {
        answers.push(Body::Deliver(own));
    }
    // Text and cards are echoed by the peer; an answer is not.
    if send.content_type() != ContentType::Answer {
        let (reply_seq, peer) = append(log, conversation);
        let echo = Deliver {
            conversation_id: send.conversation_id,
            seq: reply_seq,
            message_id: id_bytes(Uuid::now_v7()),
            client_msg_id: id_bytes(Uuid::now_v7()),
            kind: EntryKind::Message.into(),
            target_seq: None,
            sender_id: id_bytes(peer.0),
            content_type: send.content_type,
            body: Some(send.body),
            client_ts: None,
            server_ts: now_us(),
            edited_at: None,
            edit_seq: None,
            deleted: false,
            answer_seq: None,
            attachments: carried,
        };
        log.lock()
            .unwrap()
            .entries
            .entry(conversation)
            .or_default()
            .push(echo.clone());
        answers.push(Body::Deliver(echo));
    }
    answers
}

async fn serve(
    mut socket: Server,
    identity: &Mutex<(UserId, DeviceId)>,
    log: &Mutex<Log>,
    attachments: &FakeAttachments,
) {
    let mut active = false;
    while let Some(Ok(message)) = socket.next().await {
        let Message::Binary(bytes) = message else {
            continue;
        };
        let Ok(body) = decode_frame(&bytes) else {
            return;
        };
        let answers = match body {
            Body::Identify(identify) => {
                let (user, device) = *identity.lock().unwrap();
                let wanted = i32::from(push_proto::v1::Capability::Attachments);
                let on = !attachments.disabled.load(Ordering::SeqCst);
                active = identify.capabilities.contains(&wanted) && on;
                vec![Body::Ready(Ready {
                    user_id: id_bytes(user.0),
                    device_id: id_bytes(device.0),
                    heartbeat_ms: 30_000,
                    capabilities: audit::ready_capabilities(on.then_some(wanted), &identify, log),
                    attachment_max_bytes: if on { 10 * 1024 * 1024 } else { 0 },
                    audit: audit::status(log),
                })]
            }
            Body::Ping(_) => vec![Body::Pong(Pong {})],
            Body::Send(send) => {
                let (me, _) = *identity.lock().unwrap();
                on_send(send, active, me, log, attachments)
            }
            Body::Edit(edit) => {
                let (seq, _) = append(log, conversation_of(&edit.conversation_id));
                vec![Body::SendAck(ack(edit.client_msg_id, seq))]
            }
            Body::Delete(delete) => {
                let (seq, _) = append(log, conversation_of(&delete.conversation_id));
                vec![Body::SendAck(ack(delete.client_msg_id, seq))]
            }
            Body::Request(request) => vec![answer(request, log, attachments)],
            _ => Vec::new(),
        };
        for answer in answers {
            if socket
                .send(Message::Binary(encode_frame(answer).into()))
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

/// The answer to an `OpenDirect`: the conversation with the peer, created the first time.
fn opened(open: &push_proto::v1::OpenDirect, log: &Mutex<Log>) -> DirectOpened {
    let peer = UserId(Uuid::from_slice(&open.peer_user_id).unwrap_or_default());
    let id = {
        let mut log = log.lock().unwrap();
        let existing = log
            .conversations
            .iter()
            .find(|(_, (known, _))| *known == peer)
            .map(|(id, _)| *id);
        existing.unwrap_or_else(|| {
            let id = ConversationId::new();
            log.conversations.insert(id, (peer, 0));
            id
        })
    };
    DirectOpened {
        conversation_id: id_bytes(id.0),
        audit: audit::notice(log),
    }
}

fn answer(request: Request, log: &Mutex<Log>, attachments: &FakeAttachments) -> Body {
    let request_id = request.request_id;
    let refuse = |code: ErrorCode, message: &str| {
        Body::Error(push_proto::v1::Error {
            code: code.into(),
            message: message.to_owned(),
            retryable: false,
            request_id: Some(request_id),
            ..Default::default()
        })
    };
    let body = match request.body {
        Some(request::Body::OpenDirect(open)) => response::Body::DirectOpened(opened(&open, log)),
        Some(request::Body::ListConversations(_)) => {
            response::Body::Conversations(ConversationList::default())
        }
        Some(request::Body::ListContacts(_)) => response::Body::Contacts(ContactList::default()),
        Some(request::Body::HideConversation(_) | request::Body::UnhideConversation(_)) => {
            response::Body::Done(push_proto::v1::Done {})
        }
        Some(request::Body::CreateInvite(create)) => {
            response::Body::Invite(push_proto::v1::Invite {
                code: "ABCDEFGHJK".to_owned(),
                expires_at: now_us() + i64::from(create.expires_in_s) * 1_000_000,
                max_uses: create.max_uses,
                uses: 0,
            })
        }
        Some(
            body @ (request::Body::RedeemInvite(_)
            | request::Body::PreviewInvite(_)
            | request::Body::SetAuditOptOut(_)
            | request::Body::RecordAgentActions(_)),
        ) => return audit::answer(request_id, body, log),
        Some(request::Body::GetPresence(get))
            if get.user_ids.is_empty() || get.user_ids.len() > MAX_PRESENCE_BATCH =>
        {
            return refuse(ErrorCode::Invalid, "ask for 1 to 100 users");
        }
        Some(request::Body::GetPresence(get)) => {
            let hidden = log.lock().unwrap().presence_hidden;
            let minute = now_us() / 60_000_000 * 60_000_000;
            let mut asked: Vec<Vec<u8>> = Vec::new();
            for id in get.user_ids {
                if !asked.contains(&id) {
                    asked.push(id);
                }
            }
            let presences = asked
                .into_iter()
                .map(|user_id| Presence {
                    user_id,
                    state: if hidden {
                        PresenceState::Unknown
                    } else {
                        PresenceState::Offline
                    }
                    .into(),
                    last_seen: (!hidden).then_some(minute),
                })
                .collect();
            response::Body::Presences(PresenceList { presences })
        }
        Some(request::Body::SetPresenceSharing(set)) => {
            let mut log = log.lock().unwrap();
            if let Some(share) = set.share {
                log.presence_hidden = !share;
            }
            response::Body::PresenceSharing(PresenceSharing {
                share: !log.presence_hidden,
            })
        }
        Some(request::Body::FetchHistory(fetch)) => {
            let conversation = conversation_of(&fetch.conversation_id);
            let log = log.lock().unwrap();
            let before = fetch.before_seq.unwrap_or(i64::MAX);
            let older: Vec<&Deliver> = log
                .entries
                .get(&conversation)
                .map(|entries| entries.iter().filter(|entry| entry.seq < before).collect())
                .unwrap_or_default();
            let limit = match fetch.limit {
                0 => 100,
                limit => limit.min(100) as usize,
            };
            let skip = older.len().saturating_sub(limit);
            response::Body::History(push_proto::v1::HistoryPage {
                entries: older[skip..].iter().map(|entry| (*entry).clone()).collect(),
                has_more: skip > 0,
            })
        }
        Some(request::Body::AttachmentLink(link)) => {
            let message = Uuid::from_slice(&link.message_id).unwrap_or_default();
            let id = Uuid::from_slice(&link.attachment_id).unwrap_or_default();
            let carried = log.lock().unwrap().entries.values().flatten().any(|entry| {
                entry.message_id == id_bytes(message)
                    && entry
                        .attachments
                        .iter()
                        .any(|attachment| attachment.attachment_id == id_bytes(id))
            });
            if !carried {
                return refuse(ErrorCode::TargetNotFound, "no such attachment");
            }
            attachments.links.fetch_add(1, Ordering::SeqCst);
            let expires_at = now_us() + 300_000_000;
            response::Body::AttachmentLink(push_proto::v1::AttachmentLinkReply {
                url: format!("/v1/attachments/{id}?exp={expires_at}&u=fake&sig=fake"),
                expires_at,
            })
        }
        _ => return refuse(ErrorCode::Rejected, "the fake gateway does not answer this"),
    };
    Body::Response(Response {
        request_id,
        body: Some(body),
    })
}
