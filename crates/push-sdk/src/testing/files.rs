//! The files side of [`super::AutoGateway`]: the single-request and resumable file uploads
//! of the gateway (`Content-Digest` checked, sessions with chunks), the file headers of a
//! download, and what `Ready` says about files.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use axum::Router;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use push_proto::v1::{self, Capability};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{FakeAttachments, Log, Upload, attachment_error, audit, now_us};

/// The file knobs and counters of [`FakeAttachments`].
pub struct FakeFiles {
    /// Files are off: `Ready` never offers the file capability.
    pub disabled: AtomicBool,
    /// What `Ready` says is the largest file; zero is 25 MiB.
    pub max_bytes: AtomicU64,
    /// What `Ready` says is left of the user's storage; `None` is unlimited.
    pub quota_remaining: Mutex<Option<u64>>,
    /// The chunk size sessions are opened with; zero is 4 MiB.
    pub chunk_size: AtomicU64,
    /// Chunks stored but answered `503`, as if the connection dropped before the answer.
    pub drop_chunk_answers_next: AtomicUsize,
    /// Chunk requests refused `401 token_expired`, before anything is stored.
    pub expire_token_next: AtomicUsize,
    /// Chunk requests answered `503`, nothing stored.
    pub fail_chunks_next: AtomicUsize,
    /// Chunk requests answered `429` with `Retry-After: 1`, as without a free place.
    pub busy_chunks_next: AtomicUsize,
    /// How often a client asked where a session is.
    pub questions: AtomicUsize,
    /// Chunk requests refused `413 quota_exceeded` for good.
    pub reject_chunks_next: AtomicUsize,
    /// Chunk requests refused `403 device_not_ready`: a refusal the outbox retries.
    pub forbid_chunks_next: AtomicUsize,
    /// Sessions deleted by the client.
    pub aborts: AtomicUsize,
    /// Chunk requests taken, sessions opened and files stored.
    pub chunks: AtomicUsize,
    pub sessions: AtomicUsize,
    pub files: AtomicUsize,
    /// The headers of the last file upload: `(content-digest, content-disposition)`.
    pub last_headers: Mutex<Option<(String, String)>>,
    open: Mutex<HashMap<Uuid, Session>>,
}

impl Default for FakeFiles {
    fn default() -> Self {
        Self {
            disabled: AtomicBool::new(false),
            max_bytes: AtomicU64::new(0),
            quota_remaining: Mutex::new(None),
            chunk_size: AtomicU64::new(0),
            drop_chunk_answers_next: AtomicUsize::new(0),
            expire_token_next: AtomicUsize::new(0),
            fail_chunks_next: AtomicUsize::new(0),
            busy_chunks_next: AtomicUsize::new(0),
            questions: AtomicUsize::new(0),
            reject_chunks_next: AtomicUsize::new(0),
            forbid_chunks_next: AtomicUsize::new(0),
            aborts: AtomicUsize::new(0),
            chunks: AtomicUsize::new(0),
            sessions: AtomicUsize::new(0),
            files: AtomicUsize::new(0),
            last_headers: Mutex::new(None),
            open: Mutex::new(HashMap::new()),
        }
    }
}

struct Session {
    name: String,
    sha256: Vec<u8>,
    size: u64,
    received: Vec<u8>,
}

impl FakeFiles {
    /// Forgets every open session, as a server restart or the session TTL would.
    pub fn forget_sessions(&self) {
        self.open.lock().unwrap().clear();
    }
}

impl Upload {
    /// An image: its declared type is the request's `Content-Type`.
    pub(super) fn image(headers: &HeaderMap, bytes: Vec<u8>) -> Self {
        let media_type = headers
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream");
        Self {
            media_type: media_type.to_owned(),
            bytes,
            file_name: None,
            message: None,
        }
    }

    fn file(name: String, bytes: Vec<u8>) -> Self {
        Self {
            media_type: "application/octet-stream".to_owned(),
            bytes,
            file_name: Some(name),
            message: None,
        }
    }
}

fn digest_of(headers: &HeaderMap) -> Option<Vec<u8>> {
    let value = headers.get("content-digest")?.to_str().ok()?;
    let encoded = value.strip_prefix("sha-256=:")?.strip_suffix(':')?;
    STANDARD.decode(encoded).ok()
}

fn header_text(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

/// The name in `filename*=UTF-8''…`, percent-decoded.
fn name_of(headers: &HeaderMap) -> String {
    let disposition = header_text(headers, "content-disposition");
    let encoded = disposition
        .split("filename*=UTF-8''")
        .nth(1)
        .unwrap_or_default();
    let mut bytes = Vec::new();
    let mut rest = encoded.bytes();
    while let Some(byte) = rest.next() {
        if byte == b'%' {
            let hex: Vec<u8> = rest.by_ref().take(2).collect();
            let decoded = std::str::from_utf8(&hex)
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            bytes.extend(decoded);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn bearer_missing(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_none_or(str::is_empty)
}

/// The fake's answer to a digest that does not match the bytes.
fn mismatch() -> Response {
    attachment_error(StatusCode::BAD_REQUEST, "digest_mismatch")
}

fn created(attachments: &FakeAttachments, name: String, bytes: Vec<u8>) -> Response {
    let id = Uuid::now_v7();
    let upload = Upload::file(name, bytes);
    attachments.stored.lock().unwrap().insert(id, upload);
    attachments.files.files.fetch_add(1, Ordering::SeqCst);
    attachments.uploads.fetch_add(1, Ordering::SeqCst);
    let answer = json!({"attachment_id": id, "expires_at": now_us() + 24 * 3_600_000_000});
    (StatusCode::CREATED, axum::Json(answer)).into_response()
}

/// A file uploaded in one request: its digest must match the bytes.
fn upload_file(attachments: &FakeAttachments, headers: &HeaderMap, body: &Bytes) -> Response {
    let sent = digest_of(headers);
    *attachments.files.last_headers.lock().unwrap() = Some((
        header_text(headers, "content-digest"),
        header_text(headers, "content-disposition"),
    ));
    if sent.as_deref() != Some(Sha256::digest(body).as_slice()) {
        return mismatch();
    }
    created(attachments, name_of(headers), body.to_vec())
}

/// The headers a download carries for a stored file: its name and the digest of its bytes.
pub(super) fn download_headers(upload: &Upload) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(name) = &upload.file_name {
        let digest = format!(
            "sha-256=:{}:",
            STANDARD.encode(Sha256::digest(&upload.bytes))
        );
        headers.insert("content-digest", HeaderValue::from_str(&digest).unwrap());
        let disposition = format!("attachment; filename*=UTF-8''{name}");
        headers.insert(
            "content-disposition",
            HeaderValue::from_str(&disposition).unwrap(),
        );
    }
    headers
}

/// What `Ready` says: the user and device, the attachment and audit offers and, for a client
/// that advertised files while the fake offers them, the file capability, the largest file
/// and the storage left.
pub(super) fn ready(
    identify: &v1::Identify,
    (user, device): (Vec<u8>, Vec<u8>),
    (on, log): (bool, &Mutex<Log>),
    attachments: &FakeAttachments,
) -> v1::Ready {
    let wanted = i32::from(Capability::Attachments);
    let mut ready = v1::Ready {
        user_id: user,
        device_id: device,
        heartbeat_ms: 30_000,
        capabilities: audit::ready_capabilities(on.then_some(wanted), identify, log),
        attachment_max_bytes: if on { 10 * 1024 * 1024 } else { 0 },
        audit: audit::status(log),
        ..v1::Ready::default()
    };
    let capability = i32::from(Capability::FileAttachments);
    let offered = identify.capabilities.contains(&capability)
        && !attachments.files.disabled.load(Ordering::SeqCst);
    if offered {
        let max = attachments.files.max_bytes.load(Ordering::SeqCst);
        ready.capabilities.push(capability);
        ready.attachment_max_file_bytes = if max == 0 { 25 * 1024 * 1024 } else { max };
        ready.attachment_quota_remaining = *attachments.files.quota_remaining.lock().unwrap();
    }
    ready
}

/// `POST /v1/attachments`: refused without a token or as a test asks, else a file (a request
/// with a name) or an image is stored.
pub(super) fn upload(attachments: &FakeAttachments, headers: &HeaderMap, body: &Bytes) -> Response {
    if bearer_missing(headers) {
        return attachment_error(StatusCode::UNAUTHORIZED, "unauthenticated");
    }
    let failure = attachments.upload_failures.lock().unwrap().pop_front();
    if let Some((status, code)) = failure {
        return attachment_error(StatusCode::from_u16(status).unwrap(), &code);
    }
    if headers.contains_key("content-disposition") {
        return upload_file(attachments, headers, body);
    }
    let id = Uuid::now_v7();
    let upload = Upload::image(headers, body.to_vec());
    attachments.stored.lock().unwrap().insert(id, upload);
    attachments.uploads.fetch_add(1, Ordering::SeqCst);
    let answer = json!({"attachment_id": id, "expires_at": now_us() + 24 * 3_600_000_000});
    (StatusCode::CREATED, axum::Json(answer)).into_response()
}
async fn open(attachments: std::sync::Arc<FakeAttachments>, headers: HeaderMap) -> Response {
    if bearer_missing(&headers) {
        return attachment_error(StatusCode::UNAUTHORIZED, "unauthenticated");
    }
    let size = header_text(&headers, "upload-length").parse().unwrap_or(0);
    let configured = attachments.files.chunk_size.load(Ordering::SeqCst);
    let chunk_size = if configured == 0 {
        4 * 1024 * 1024
    } else {
        configured
    };
    let session = Session {
        name: name_of(&headers),
        sha256: digest_of(&headers).unwrap_or_default(),
        size,
        received: Vec::new(),
    };
    let id = Uuid::now_v7();
    attachments.files.open.lock().unwrap().insert(id, session);
    attachments.files.sessions.fetch_add(1, Ordering::SeqCst);
    let answer = json!({
        "upload_id": id, "offset": 0, "chunk_size": chunk_size,
        "expires_at": now_us() + 24 * 3_600_000_000,
    });
    (StatusCode::CREATED, axum::Json(answer)).into_response()
}

/// The refusal a test asked for a chunk request, if any.
fn refused_chunk(attachments: &FakeAttachments) -> Option<Response> {
    let files = &attachments.files;
    if FakeAttachments::take(&files.expire_token_next) {
        return Some(attachment_error(StatusCode::UNAUTHORIZED, "token_expired"));
    }
    if FakeAttachments::take(&files.fail_chunks_next) {
        let answer = (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "0")]);
        return Some(answer.into_response());
    }
    if FakeAttachments::take(&files.busy_chunks_next) {
        let body = axum::Json(json!({"error": "rate_limited", "message": "busy"}));
        let answer = (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")], body);
        return Some(answer.into_response());
    }
    if FakeAttachments::take(&files.forbid_chunks_next) {
        return Some(attachment_error(StatusCode::FORBIDDEN, "device_not_ready"));
    }
    let rejected = FakeAttachments::take(&files.reject_chunks_next);
    rejected.then(|| attachment_error(StatusCode::PAYLOAD_TOO_LARGE, "quota_exceeded"))
}

fn offset_headers(offset: usize) -> [(&'static str, String); 1] {
    [("upload-offset", offset.to_string())]
}

fn no_such_upload() -> Response {
    attachment_error(StatusCode::NOT_FOUND, "not_found")
}

async fn chunk(
    attachments: std::sync::Arc<FakeAttachments>,
    id: Uuid,
    offset: usize,
    (headers, body): (HeaderMap, Bytes),
) -> Response {
    attachments.files.chunks.fetch_add(1, Ordering::SeqCst);
    if let Some(refused) = refused_chunk(&attachments) {
        return refused;
    }
    let mut open = attachments.files.open.lock().unwrap();
    let Some(session) = open.get_mut(&id) else {
        return no_such_upload();
    };
    if offset != session.received.len() {
        let current = offset_headers(session.received.len());
        return (StatusCode::CONFLICT, current, "offset_mismatch").into_response();
    }
    if digest_of(&headers).as_deref() != Some(Sha256::digest(&body).as_slice()) {
        return mismatch();
    }
    session.received.extend_from_slice(&body);
    let dropped = FakeAttachments::take(&attachments.files.drop_chunk_answers_next);
    if dropped {
        return (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "0")]).into_response();
    }
    (
        StatusCode::NO_CONTENT,
        offset_headers(session.received.len()),
    )
        .into_response()
}

async fn status(attachments: std::sync::Arc<FakeAttachments>, id: Uuid) -> Response {
    attachments.files.questions.fetch_add(1, Ordering::SeqCst);
    let open = attachments.files.open.lock().unwrap();
    match open.get(&id) {
        Some(session) => (
            StatusCode::NO_CONTENT,
            offset_headers(session.received.len()),
        )
            .into_response(),
        None => no_such_upload(),
    }
}

async fn abort(attachments: std::sync::Arc<FakeAttachments>, id: Uuid) -> Response {
    attachments.files.open.lock().unwrap().remove(&id);
    attachments.files.aborts.fetch_add(1, Ordering::SeqCst);
    StatusCode::NO_CONTENT.into_response()
}

async fn complete(attachments: std::sync::Arc<FakeAttachments>, id: Uuid) -> Response {
    let session = attachments.files.open.lock().unwrap().remove(&id);
    let Some(session) = session else {
        return no_such_upload();
    };
    if session.received.len() as u64 != session.size {
        attachments.files.open.lock().unwrap().insert(id, session);
        return attachment_error(StatusCode::CONFLICT, "incomplete");
    }
    if session.sha256 != Sha256::digest(&session.received).as_slice() {
        return mismatch();
    }
    created(&attachments, session.name, session.received)
}

/// The routes of `/v1/attachments/uploads`.
pub(super) fn routes(attachments: std::sync::Arc<FakeAttachments>) -> Router {
    use axum::extract::Query;
    use axum::routing::put;

    let (opened, chunked, checked, completed, aborted) = (
        attachments.clone(),
        attachments.clone(),
        attachments.clone(),
        attachments.clone(),
        attachments,
    );
    Router::new()
        .route(
            "/v1/attachments/uploads",
            post(move |headers: HeaderMap| open(opened.clone(), headers)),
        )
        .route(
            "/v1/attachments/uploads/{id}",
            put(
                move |Path(id): Path<Uuid>,
                      Query(query): Query<HashMap<String, usize>>,
                      headers: HeaderMap,
                      body: Bytes| {
                    let offset = query.get("offset").copied().unwrap_or(0);
                    chunk(chunked.clone(), id, offset, (headers, body))
                },
            )
            .head(move |Path(id): Path<Uuid>| status(checked.clone(), id))
            .delete(move |Path(id): Path<Uuid>| abort(aborted.clone(), id)),
        )
        .route(
            "/v1/attachments/uploads/{id}/complete",
            post(move |Path(id): Path<Uuid>| complete(completed.clone(), id)),
        )
}
