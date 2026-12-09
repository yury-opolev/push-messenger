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
    ContactList, ContentType, ConversationList, Deliver, DirectOpened, EntryKind, ErrorCode,
    InviteRedeemed, Pong, Presence, PresenceList, PresenceSharing, PresenceState, Ready, Request,
    Response, SendAck, request, response,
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

/// A gateway that answers by itself, for tests that drive the SDK from outside Rust (the
/// bindings'): `Identify` gets `Ready` for the identity [`FakeAuth`] issues, `Ping` gets
/// `Pong`, every send, edit and delete is stored with the next `seq` of its conversation,
/// and every text message or card sent is answered by the peer with the same content,
/// delivered next (answers are not echoed).
/// `OpenDirect`, `CreateInvite`, `RedeemInvite` and the listings are answered; so are
/// `GetPresence` (every user offline, last seen this minute; unknown while sharing is
/// off) and `SetPresenceSharing` (on until switched off, per gateway). Activity frames are
/// taken silently. Any other request is refused with `rejected`.
pub struct AutoGateway {
    pub url: String,
}

#[derive(Default)]
struct Log {
    /// Each conversation's peer and last `seq`.
    conversations: HashMap<ConversationId, (UserId, i64)>,
    presence_hidden: bool,
}

impl AutoGateway {
    pub async fn start(identity: Arc<Mutex<(UserId, DeviceId)>>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1/socket", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Log::default()));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (identity, log) = (identity.clone(), log.clone());
                tokio::spawn(async move {
                    if let Ok(socket) = accept_async(stream).await {
                        serve(socket, &identity, &log).await;
                    }
                });
            }
        });
        Self { url }
    }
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

fn ack(client_msg_id: Vec<u8>, seq: i64) -> Body {
    Body::SendAck(SendAck {
        client_msg_id,
        message_id: id_bytes(Uuid::now_v7()),
        seq,
        server_ts: now_us(),
    })
}

async fn serve(mut socket: Server, identity: &Mutex<(UserId, DeviceId)>, log: &Mutex<Log>) {
    while let Some(Ok(message)) = socket.next().await {
        let Message::Binary(bytes) = message else {
            continue;
        };
        let Ok(body) = decode_frame(&bytes) else {
            return;
        };
        let answers = match body {
            Body::Identify(_) => {
                let (user, device) = *identity.lock().unwrap();
                vec![Body::Ready(Ready {
                    user_id: id_bytes(user.0),
                    device_id: id_bytes(device.0),
                    heartbeat_ms: 30_000,
                    capabilities: Vec::new(),
                })]
            }
            Body::Ping(_) => vec![Body::Pong(Pong {})],
            Body::Send(send) => {
                let conversation = conversation_of(&send.conversation_id);
                let (seq, _) = append(log, conversation);
                let echoed = send.content_type() != ContentType::Answer;
                let mut answers = vec![ack(send.client_msg_id, seq)];
                // Text and cards are echoed by the peer; an answer is not.
                if echoed {
                    let (reply_seq, peer) = append(log, conversation);
                    answers.push(Body::Deliver(Deliver {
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
                        attachments: Vec::new(),
                    }));
                }
                answers
            }
            Body::Edit(edit) => {
                let (seq, _) = append(log, conversation_of(&edit.conversation_id));
                vec![ack(edit.client_msg_id, seq)]
            }
            Body::Delete(delete) => {
                let (seq, _) = append(log, conversation_of(&delete.conversation_id));
                vec![ack(delete.client_msg_id, seq)]
            }
            Body::Request(request) => vec![answer(request, log)],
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

fn answer(request: Request, log: &Mutex<Log>) -> Body {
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
        Some(request::Body::OpenDirect(open)) => {
            let peer = UserId(Uuid::from_slice(&open.peer_user_id).unwrap_or_default());
            let mut log = log.lock().unwrap();
            let existing = log
                .conversations
                .iter()
                .find(|(_, (known, _))| *known == peer)
                .map(|(id, _)| *id);
            let id = existing.unwrap_or_else(|| {
                let id = ConversationId::new();
                log.conversations.insert(id, (peer, 0));
                id
            });
            response::Body::DirectOpened(DirectOpened {
                conversation_id: id_bytes(id.0),
            })
        }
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
        Some(request::Body::RedeemInvite(redeem)) if redeem.code == UNKNOWN_INVITE => {
            return refuse(ErrorCode::InviteNotFound, "no such invite");
        }
        Some(request::Body::RedeemInvite(_)) => response::Body::InviteRedeemed(InviteRedeemed {
            user_id: id_bytes(Uuid::now_v7()),
        }),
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
        _ => return refuse(ErrorCode::Rejected, "the fake gateway does not answer this"),
    };
    Body::Response(Response {
        request_id,
        body: Some(body),
    })
}
