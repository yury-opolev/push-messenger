//! The HTTP attachment routes (image attachments design §2), mounted beside `/v1/socket`
//! when `PUSH_ATTACHMENTS_ENABLED=true`:
//!
//! - `POST /v1/attachments` streams an image to message-svc's `Attachments/Upload` on
//!   behalf of the device of a bearer access token, and answers
//!   `201 {"attachment_id", "expires_at"}`.
//! - `GET /v1/attachments/{id}?exp&u&sig` streams an attachment back from
//!   `Attachments/Download`. It takes no token: message-svc checks the link's signature.
//!   The body must be sent within what is left of the link, from 1 to 10 minutes.
//!
//! At most `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` requests are served at once, each
//! until its response body is sent; one more is answered 503 with `Retry-After: 1`. A
//! link's user streams at most [`DOWNLOADS_PER_USER`] downloads at once; one more is
//! answered 429 with `Retry-After: 1`.
//!
//! Errors are JSON `{"error": "<code>", "message": "...", "retryable": false}`.
//! Tokens, signatures and image bytes are never logged.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{Stream, stream};
use http_body_util::BodyExt as _;
use push_proto::internal::v1::attachments_client::AttachmentsClient;
use push_proto::internal::v1::{
    DownloadPart, DownloadRequest, UploadPart, UploadStart, download_part, upload_part,
};
use push_proto::v1::ErrorCode;
use push_proto::{error_from_status, id, id_bytes};
use tokio::sync::{Semaphore, mpsc};
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Code;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::Channel;
use uuid::Uuid;

use crate::server::{BearerToken, verify};
use crate::tokens::{TokenError, Verifier};

/// message-svc's `Attachments` API, every call carrying the gateway's internal token.
pub(crate) type AttachmentsApi = AttachmentsClient<InterceptedService<Channel, BearerToken>>;

/// The bytes of one chunk sent to message-svc.
const CHUNK: usize = 64 * 1024;

const SECURITY_POLICY: &str = "default-src 'none'; img-src 'self'";

/// The least time a download's body gets, however soon its link expires.
const MIN_BODY_TIME: Duration = Duration::from_secs(60);
/// The most time a download's body gets.
const MAX_BODY_TIME: Duration = Duration::from_secs(10 * 60);

/// The downloads one link user streams at once, from this gateway.
pub(crate) const DOWNLOADS_PER_USER: usize = 4;

/// What the routes need.
#[derive(Clone)]
pub(crate) struct Attachments {
    pub(crate) api: AttachmentsApi,
    pub(crate) verifier: Verifier,
    /// The largest upload body, in bytes.
    pub(crate) max_bytes: u64,
    /// The attachment requests served at once.
    pub(crate) max_concurrent_requests: usize,
    /// The downloads each user is streaming.
    pub(crate) downloads: UserDownloads,
}

/// The downloads in progress per user, each up to a maximum.
#[derive(Clone)]
pub(crate) struct UserDownloads {
    held: Arc<Mutex<HashMap<Uuid, usize>>>,
    max: usize,
}

impl UserDownloads {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            held: Arc::default(),
            max,
        }
    }

    /// A place for one more download of `user`, held until dropped; `None` when the user
    /// already has the maximum.
    fn try_hold(&self, user: Uuid) -> Option<DownloadPlace> {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let count = held.entry(user).or_default();
        if *count >= self.max {
            return None;
        }
        *count += 1;
        Some(DownloadPlace {
            downloads: self.clone(),
            user,
        })
    }
}

/// One download's place among its user's.
struct DownloadPlace {
    downloads: UserDownloads,
    user: Uuid,
}

impl Drop for DownloadPlace {
    fn drop(&mut self) {
        let mut held = self
            .downloads
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = held.get_mut(&self.user) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.user);
            }
        }
    }
}

fn too_many_downloads() -> Response {
    retry_later(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        "too many downloads at once; retry",
        1,
    )
}

/// The two routes, behind [`admitted`]. The upload route has no body limit of axum's: it
/// counts the bytes itself.
pub(crate) fn router(attachments: Attachments) -> Router {
    let max_concurrent_requests = attachments.max_concurrent_requests;
    let routes = Router::new()
        .route(
            "/v1/attachments",
            post(upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/v1/attachments/{id}", get(download))
        .with_state(attachments);
    admitted(routes, max_concurrent_requests)
}

/// `routes` serving at most `max` requests at once: each holds its place until its
/// response body is sent (or dropped); one more is answered 503 with `Retry-After: 1`.
fn admitted(routes: Router, max: usize) -> Router {
    routes.layer(middleware::from_fn_with_state(
        Arc::new(Semaphore::new(max)),
        admit,
    ))
}

async fn admit(State(places): State<Arc<Semaphore>>, request: Request, next: Next) -> Response {
    let Ok(place) = places.try_acquire_owned() else {
        return retry_later(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "too many attachment requests now; retry",
            1,
        );
    };
    next.run(request).await.map(|body| {
        Body::new(body.map_frame(move |frame| {
            let _held = &place;
            frame
        }))
    })
}

/// An error answer: never cached, never sniffed.
fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    let retryable = matches!(
        status,
        StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::SERVICE_UNAVAILABLE
    ) && code != "not_available";
    let body = serde_json::json!({
        "error": code,
        "message": message,
        "retryable": retryable,
    });
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body.to_string(),
    )
        .into_response()
}

/// [`refusal`] with `Retry-After`.
fn retry_later(status: StatusCode, code: &str, message: &str, after_s: u32) -> Response {
    let mut response = refusal(status, code, message);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(after_s.max(1)));
    response
}

fn too_large() -> Response {
    refusal(
        StatusCode::PAYLOAD_TOO_LARGE,
        "too_large",
        "the image is too large",
    )
}

/// The token of `Authorization: Bearer <token>`.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// `ERROR_CODE_RATE_LIMITED` as `rate_limited`.
fn snake(code: ErrorCode) -> String {
    code.as_str_name()
        .trim_start_matches("ERROR_CODE_")
        .to_ascii_lowercase()
}

/// Why streaming the request body stopped.
enum Pumped {
    /// The body is over the limit.
    TooLarge,
    /// The client's body failed (it went away, or sent a broken encoding).
    Broken,
}

async fn upload(
    State(attachments): State<Attachments>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(token) = bearer_token(&headers) else {
        return refusal(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "an access token is required",
        );
    };
    let claims = match verify(&attachments.verifier, token).await {
        Ok(claims) => claims,
        Err(TokenError::Invalid) => {
            return refusal(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "the access token is not valid",
            );
        }
        Err(TokenError::Expired) => {
            return refusal(
                StatusCode::UNAUTHORIZED,
                "token_expired",
                "the access token has expired",
            );
        }
        Err(TokenError::KeysUnavailable) => {
            return retry_later(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "access tokens cannot be checked now; retry",
                1,
            );
        }
    };
    let content_length = match headers.get(header::CONTENT_LENGTH) {
        None => None,
        Some(value) => match value.to_str().ok().and_then(|value| value.parse().ok()) {
            Some(length) => Some(length),
            None => {
                return refusal(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "Content-Length is not a number",
                );
            }
        },
    };
    if content_length.is_some_and(|length: u64| length > attachments.max_bytes) {
        return too_large();
    }
    let declared_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let start = UploadPart {
        part: Some(upload_part::Part::Start(UploadStart {
            user_id: id_bytes(claims.user),
            device_id: id_bytes(claims.device),
            issued_at: claims.issued_at,
            declared_type,
            content_length,
        })),
    };
    let (parts, receiver) = mpsc::channel(4);
    // The channel is empty: the first part always fits.
    let _ = parts.try_send(start);
    let mut api = attachments.api.clone();
    let call = api.upload(ReceiverStream::new(receiver));
    let pump = pump(body, parts, attachments.max_bytes);
    tokio::pin!(call, pump);
    let mut pumping = true;
    // Dropping the call on a refused body cancels the upload: message-svc stores nothing.
    let answer = loop {
        tokio::select! {
            answer = &mut call => break answer,
            pumped = &mut pump, if pumping => match pumped {
                Ok(()) => pumping = false,
                Err(Pumped::TooLarge) => return too_large(),
                Err(Pumped::Broken) => {
                    return refusal(StatusCode::BAD_REQUEST, "bad_request", "the request body broke off");
                }
            },
        }
    };
    match answer {
        Ok(reply) => {
            let reply = reply.into_inner();
            let Ok(attachment) = id(&reply.attachment_id) else {
                tracing::warn!("message-svc answered an upload without a valid id");
                return unavailable();
            };
            tracing::info!(
                user = %claims.user,
                device = %claims.device,
                %attachment,
                size = reply.size,
                media_type = reply.media_type,
                "attachment uploaded"
            );
            let body = serde_json::json!({
                "attachment_id": attachment.hyphenated().to_string(),
                "expires_at": reply.expires_at,
            });
            (
                StatusCode::CREATED,
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                body.to_string(),
            )
                .into_response()
        }
        Err(status) => upload_refused(&status),
    }
}

/// Streams the request body into `parts` in chunks of at most [`CHUNK`], counting bytes;
/// stops past `max_bytes`. Ends the upload stream (drops `parts`) when the body ends.
async fn pump(body: Body, parts: mpsc::Sender<UploadPart>, max_bytes: u64) -> Result<(), Pumped> {
    let mut stream = body.into_data_stream();
    let mut received: u64 = 0;
    while let Some(data) = stream.next().await {
        let data = data.map_err(|_| Pumped::Broken)?;
        received += data.len() as u64;
        if received > max_bytes {
            return Err(Pumped::TooLarge);
        }
        for chunk in data.chunks(CHUNK) {
            let part = UploadPart {
                part: Some(upload_part::Part::Chunk(chunk.to_vec())),
            };
            // message-svc already answered (a refusal): the call's answer says why.
            if parts.send(part).await.is_err() {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn unavailable() -> Response {
    retry_later(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "attachments are unavailable now; retry",
        1,
    )
}

/// Whether `status` says the upload's deadline passed: message-svc's deadline, or the
/// channel's own timeout (which tonic reports as `CANCELLED`, "Timeout expired").
fn timed_out(status: &tonic::Status) -> bool {
    match status.code() {
        Code::DeadlineExceeded => true,
        Code::Cancelled => status.message() == tonic::TimeoutExpired(()).to_string(),
        _ => false,
    }
}

/// The HTTP answer to an upload message-svc refused.
fn upload_refused(status: &tonic::Status) -> Response {
    if timed_out(status) {
        return refusal(
            StatusCode::REQUEST_TIMEOUT,
            "timeout",
            "the upload took too long",
        );
    }
    let error = error_from_status(status);
    let code = snake(error.code());
    match status.code() {
        Code::ResourceExhausted => retry_later(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            &error.message,
            error.retry_after_s.unwrap_or(1),
        ),
        Code::OutOfRange => too_large(),
        Code::InvalidArgument => match error.message.as_str() {
            "unsupported type" => refusal(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_type",
                "only PNG, JPEG, GIF and WebP images are taken",
            ),
            reason @ ("too many pixels" | "too many frames" | "undecodable") => refusal(
                StatusCode::UNPROCESSABLE_ENTITY,
                &reason.replace(' ', "_"),
                reason,
            ),
            _ => refusal(StatusCode::UNPROCESSABLE_ENTITY, "invalid", &error.message),
        },
        Code::Unauthenticated => refusal(StatusCode::UNAUTHORIZED, &code, &error.message),
        Code::PermissionDenied => refusal(StatusCode::FORBIDDEN, &code, &error.message),
        Code::FailedPrecondition => refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_available",
            "attachments are not available",
        ),
        Code::Unavailable if error.code() == ErrorCode::DeviceNotReady => retry_later(
            StatusCode::SERVICE_UNAVAILABLE,
            "device_not_ready",
            "the device is not ready yet; retry shortly",
            1,
        ),
        other => {
            tracing::warn!(code = ?other, "an upload failed");
            unavailable()
        }
    }
}

fn forbidden() -> Response {
    refusal(
        StatusCode::FORBIDDEN,
        "forbidden",
        "the link is not valid or has expired",
    )
}

fn not_found() -> Response {
    refusal(StatusCode::NOT_FOUND, "not_found", "no such attachment")
}

/// The parts of a link's query, if they are all there and well formed.
fn link_parts(query: &HashMap<String, String>) -> Option<(i64, Uuid, String)> {
    let expires_at = query.get("exp")?.parse().ok()?;
    let user = Uuid::parse_str(query.get("u")?).ok()?;
    let signature = query.get("sig").filter(|sig| !sig.is_empty())?;
    Some((expires_at, user, signature.clone()))
}

async fn download(
    State(attachments): State<Attachments>,
    Path(attachment): Path<String>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Response {
    let Ok(attachment) = Uuid::parse_str(&attachment) else {
        return not_found();
    };
    let Some((expires_at, user, signature)) =
        query.ok().and_then(|Query(query)| link_parts(&query))
    else {
        return forbidden();
    };
    let request = DownloadRequest {
        attachment_id: id_bytes(attachment),
        expires_at,
        user_id: id_bytes(user),
        signature,
    };
    let mut parts = match attachments.api.clone().download(request).await {
        Ok(parts) => parts.into_inner(),
        Err(status) => return download_refused(&status),
    };
    let head = match parts.message().await {
        Ok(Some(DownloadPart {
            part: Some(download_part::Part::Head(head)),
        })) => head,
        Ok(_) => {
            tracing::warn!("message-svc began a download without its head");
            return unavailable();
        }
        Err(status) => return download_refused(&status),
    };
    let Ok(media_type) = HeaderValue::from_str(&head.media_type) else {
        tracing::warn!("message-svc named a media type unfit for a header");
        return unavailable();
    };
    // Counted once message-svc has verified the link, so a forged `u` takes no one's place.
    let Some(place) = attachments.downloads.try_hold(user) else {
        return too_many_downloads();
    };
    let chunks = parts.map(move |part| {
        let _held = &place;
        part
    });
    let chunks = chunks.map(|part| match part {
        Ok(DownloadPart {
            part: Some(download_part::Part::Chunk(chunk)),
        }) => Ok(chunk),
        Ok(_) => Err(std::io::Error::other("an unexpected part in a download")),
        Err(status) => Err(std::io::Error::other(status)),
    });
    let now = unix_micros();
    let chunks = within(chunks, body_deadline(head.link_expires_at, now));
    let max_age = cache_seconds(head.link_expires_at, now);
    let headers = [
        (header::CONTENT_TYPE, media_type),
        (header::CONTENT_LENGTH, HeaderValue::from(head.size)),
        (
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("inline"),
        ),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(SECURITY_POLICY),
        ),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_str(&format!("private, max-age={max_age}"))
                .expect("a valid header value"),
        ),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-site"),
        ),
    ];
    (StatusCode::OK, headers, Body::from_stream(chunks)).into_response()
}

/// The HTTP answer to a download message-svc refused.
fn download_refused(status: &tonic::Status) -> Response {
    match status.code() {
        Code::PermissionDenied => forbidden(),
        Code::NotFound => not_found(),
        other => {
            tracing::warn!(code = ?other, "a download failed");
            unavailable()
        }
    }
}

/// Whole seconds from `now` until the link expires (both µs), at least 0.
fn cache_seconds(link_expires_at: i64, now: i64) -> i64 {
    (link_expires_at.saturating_sub(now) / 1_000_000).max(0)
}

/// How long a download's body may take to send: what is left of the link's lifetime at
/// `now` (both µs), from [`MIN_BODY_TIME`] to [`MAX_BODY_TIME`].
fn body_deadline(link_expires_at: i64, now: i64) -> Duration {
    let left = u64::try_from(link_expires_at.saturating_sub(now)).unwrap_or(0);
    Duration::from_micros(left).clamp(MIN_BODY_TIME, MAX_BODY_TIME)
}

/// `chunks` until they end or `deadline` passes, whichever is first; at the deadline a
/// `TimedOut` error ends the stream, so the response is cut off rather than ended short.
fn within<S>(chunks: S, deadline: Duration) -> impl Stream<Item = std::io::Result<Bytes>> + Send
where
    S: Stream<Item = std::io::Result<Bytes>> + Send + 'static,
{
    let timer = Box::pin(tokio::time::sleep(deadline));
    stream::unfold(Some((Box::pin(chunks), timer)), |state| async move {
        let (mut chunks, mut timer) = state?;
        tokio::select! {
            biased;
            chunk = chunks.next() => chunk.map(|chunk| (chunk, Some((chunks, timer)))),
            () = &mut timer => {
                tracing::info!("a download outlasted its deadline and was cut off");
                let late = std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "the download outlasted its deadline",
                );
                Some((Err(late), None))
            }
        }
    })
}

fn unix_micros() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_micros() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn http_errors_preserve_the_flat_shape_and_advertise_retryability() {
        let cases = [
            (StatusCode::BAD_REQUEST, "bad_request", false),
            (StatusCode::UNAUTHORIZED, "token_expired", false),
            (StatusCode::FORBIDDEN, "forbidden", false),
            (StatusCode::NOT_FOUND, "not_found", false),
            (StatusCode::REQUEST_TIMEOUT, "timeout", true),
            (StatusCode::PAYLOAD_TOO_LARGE, "too_large", false),
            (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_type",
                false,
            ),
            (StatusCode::UNPROCESSABLE_ENTITY, "undecodable", false),
            (StatusCode::TOO_MANY_REQUESTS, "rate_limited", true),
            (StatusCode::SERVICE_UNAVAILABLE, "unavailable", true),
            (StatusCode::SERVICE_UNAVAILABLE, "device_not_ready", true),
            (StatusCode::SERVICE_UNAVAILABLE, "not_available", false),
        ];
        for (status, code, retryable) in cases {
            let response = refusal(status, code, "reason");
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["error"], code);
            assert_eq!(body["message"], "reason");
            assert_eq!(body["retryable"], retryable, "{code}");
        }
    }

    #[test]
    fn the_bearer_token_is_read_whatever_the_case_of_the_scheme() {
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
            headers
        };
        assert_eq!(bearer_token(&with("Bearer abc")), Some("abc"));
        assert_eq!(bearer_token(&with("bearer abc")), Some("abc"));
        assert_eq!(bearer_token(&with("Basic abc")), None);
        assert_eq!(bearer_token(&with("Bearer ")), None);
        assert_eq!(bearer_token(&HeaderMap::new()), None);
    }

    #[test]
    fn the_cache_lifetime_is_what_is_left_of_the_link() {
        assert_eq!(cache_seconds(301_500_000, 1_000_000), 300);
        assert_eq!(cache_seconds(1_000_000, 2_000_000), 0);
    }

    #[test]
    fn message_svc_refusals_map_to_http_statuses() {
        use push_proto::error_status;
        use push_proto::v1::Error;
        let refused = |code: Code, error: ErrorCode, message: &str, retry: Option<u32>| {
            upload_refused(&error_status(
                code,
                Error {
                    code: error.into(),
                    message: message.to_owned(),
                    retry_after_s: retry,
                    ..Error::default()
                },
            ))
        };
        let limited = refused(
            Code::ResourceExhausted,
            ErrorCode::RateLimited,
            "slow down",
            Some(42),
        );
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(limited.headers()[header::RETRY_AFTER], "42");
        let cases = [
            (Code::OutOfRange, ErrorCode::Invalid, "too large", 413),
            (
                Code::InvalidArgument,
                ErrorCode::Invalid,
                "unsupported type",
                415,
            ),
            (
                Code::InvalidArgument,
                ErrorCode::Invalid,
                "too many pixels",
                422,
            ),
            (
                Code::InvalidArgument,
                ErrorCode::Invalid,
                "the first part",
                422,
            ),
            (Code::Unauthenticated, ErrorCode::PasswordChanged, "x", 401),
            (Code::PermissionDenied, ErrorCode::UnknownDevice, "x", 403),
            (Code::FailedPrecondition, ErrorCode::NotAvailable, "x", 503),
            (Code::Internal, ErrorCode::Unspecified, "x", 503),
        ];
        for (code, error, message, expected) in cases {
            let answer = refused(code, error, message, None);
            assert_eq!(answer.status().as_u16(), expected, "{code:?} {message}");
        }
        let not_ready = refused(Code::Unavailable, ErrorCode::DeviceNotReady, "x", None);
        assert_eq!(not_ready.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(not_ready.headers()[header::RETRY_AFTER], "1");
    }

    #[test]
    fn a_download_body_gets_what_is_left_of_its_link_from_a_minute_to_ten() {
        let now = 1_000_000_000;
        let at = |seconds: i64| now + seconds * 1_000_000;
        assert_eq!(body_deadline(at(300), now), Duration::from_secs(300));
        assert_eq!(body_deadline(at(5), now), Duration::from_secs(60));
        assert_eq!(body_deadline(at(-5), now), Duration::from_secs(60));
        assert_eq!(body_deadline(at(3600), now), Duration::from_secs(600));
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_still_streaming_at_its_deadline_is_cut_off() {
        let chunks =
            tokio_stream::iter([Ok(Bytes::from_static(b"first"))]).chain(tokio_stream::pending());
        let mut body = std::pin::pin!(within(chunks, Duration::from_secs(60)));
        let started = tokio::time::Instant::now();
        assert_eq!(body.next().await.unwrap().unwrap(), "first");
        let error = body.next().await.unwrap().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed(), Duration::from_secs(60));
        assert!(body.next().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_done_before_its_deadline_is_passed_whole() {
        let chunks =
            tokio_stream::iter([Ok(Bytes::from_static(b"a")), Ok(Bytes::from_static(b"b"))]);
        let body: Vec<_> = within(chunks, Duration::from_secs(60))
            .map(Result::unwrap)
            .collect()
            .await;
        assert_eq!(body, ["a", "b"]);
    }

    #[test]
    fn a_user_holds_at_most_its_downloads_until_one_ends() {
        let downloads = UserDownloads::new(2);
        let (alice, bob) = (Uuid::now_v7(), Uuid::now_v7());
        let first = downloads.try_hold(alice).unwrap();
        let _second = downloads.try_hold(alice).unwrap();
        assert!(downloads.try_hold(alice).is_none());
        assert!(downloads.try_hold(bob).is_some(), "each user has their own");
        drop(first);
        assert!(downloads.try_hold(alice).is_some());
    }

    #[test]
    fn a_user_over_the_downloads_is_told_to_retry_in_a_second() {
        let refused = too_many_downloads();
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.headers()[header::RETRY_AFTER], "1");
    }

    #[tokio::test]
    async fn requests_over_the_cap_are_refused_until_a_body_is_sent() {
        use tower::ServiceExt as _;
        let routes = Router::new().route("/", get(|| async { "ok" }));
        let app = admitted(routes, 1);
        let get = || axum::http::Request::get("/").body(Body::empty()).unwrap();
        // The first answer's body is not read yet: its place is still taken.
        let first = app.clone().oneshot(get()).await.unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        let refused = app.clone().oneshot(get()).await.unwrap();
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(refused.headers()[header::RETRY_AFTER], "1");
        let bytes = axum::body::to_bytes(refused.into_body(), 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "unavailable");

        let sent = axum::body::to_bytes(first.into_body(), 1024).await.unwrap();
        assert_eq!(sent, "ok");
        let next = app.oneshot(get()).await.unwrap();
        assert_eq!(next.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn an_upload_past_its_deadline_is_a_timeout() {
        let error_code = |response: Response| async move {
            let bytes = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["error"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        // A deadline message-svc reports, and the channel's own timeout as tonic reports it.
        let elapsed = tonic::Status::from_error(Box::new(tonic::TimeoutExpired(())));
        for status in [tonic::Status::deadline_exceeded("late"), elapsed] {
            let answer = upload_refused(&status);
            assert_eq!(answer.status(), StatusCode::REQUEST_TIMEOUT, "{status:?}");
            assert_eq!(error_code(answer).await, "timeout");
        }
        let cancelled = upload_refused(&tonic::Status::cancelled("gone"));
        assert_eq!(cancelled.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
