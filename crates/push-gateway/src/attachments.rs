//! The HTTP attachment routes (image attachments design §2), mounted beside `/v1/socket`
//! when `PUSH_ATTACHMENTS_ENABLED=true`:
//!
//! - `POST /v1/attachments` streams an image to message-svc's `Attachments/Upload` on
//!   behalf of the device of a bearer access token, and answers
//!   `201 {"attachment_id", "expires_at"}`.
//! - `GET /v1/attachments/{id}` streams an attachment back from `Attachments/Download`, for
//!   the device of a bearer access token. With `?exp&u&sig` it takes no token: message-svc
//!   checks the link's signature, which may come in a header instead. Each of the three forms
//!   can be switched off (`PUSH_ATTACHMENT_DOWNLOAD_METHODS`). The body must be sent within what is left of the link, from
//!   1 to 10 minutes; a token gets the time of a new link.
//!
//! At most `PUSH_ATTACHMENT_MAX_CONCURRENT_REQUESTS` requests are served at once, each
//! until its response body is sent; one more is answered 503 with `Retry-After: 1`. A
//! user streams at most [`DOWNLOADS_PER_USER`] downloads at once; one more is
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
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{Stream, stream};
use http_body_util::BodyExt as _;
use push_proto::internal::v1::attachments_client::AttachmentsClient;
use push_proto::internal::v1::upload_sessions_client::UploadSessionsClient;
use push_proto::internal::v1::{DownloadHead, DownloadPart, DownloadRequest, download_part};
use push_proto::v1::ErrorCode;
use push_proto::{DownloadMethods, error_from_status, id_bytes};
use tokio::sync::{Semaphore, mpsc};
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Code;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::Channel;
use uuid::Uuid;

mod body;
mod body_time;
mod download_access;
mod download_headers;
mod download_refused;
mod resumable;
mod upload_file;

use crate::config::Config;
use crate::limits::Limits;
use crate::server::{BearerToken, verify};
use crate::tokens::{Claims, TokenError, Verifier};
use body::{driven, pump, upload_chunk};
pub(crate) use body_time::MAX_BODY_TIME;
use body_time::{body_time, call, within as taking};
use download_access::Access;
use download_headers::{download_headers, download_status, requested_range, unsatisfiable};
use download_refused::download_refused;
use upload_file::UploadRequest;

/// message-svc's `Attachments` API, every call carrying the gateway's internal token.
pub(crate) type AttachmentsApi = AttachmentsClient<InterceptedService<Channel, BearerToken>>;

/// message-svc's `UploadSessions` API, every call carrying the gateway's internal token.
pub(crate) type SessionsApi = UploadSessionsClient<InterceptedService<Channel, BearerToken>>;

/// message-svc's attachment APIs on one channel.
#[derive(Clone)]
pub(crate) struct Apis {
    pub(crate) uploads: AttachmentsApi,
    pub(crate) sessions: SessionsApi,
}

impl Apis {
    pub(crate) fn new(channel: Channel, token: BearerToken) -> Self {
        Self {
            uploads: AttachmentsClient::with_interceptor(channel.clone(), token.clone()),
            sessions: UploadSessionsClient::with_interceptor(channel, token),
        }
    }
}

/// The least time a download's body gets, however soon its link expires.
const MIN_BODY_TIME: Duration = Duration::from_secs(60);
/// The most time a download's body gets.
const MAX_DOWNLOAD_TIME: Duration = Duration::from_secs(10 * 60);

/// The downloads one link user streams at once, from this gateway.
pub(crate) const DOWNLOADS_PER_USER: usize = 4;

/// What the routes need.
#[derive(Clone)]
pub(crate) struct Attachments {
    pub(crate) api: Apis,
    pub(crate) verifier: Verifier,
    pub(crate) limits: Limits,
    /// The largest upload body, in bytes.
    pub(crate) max_bytes: u64,
    /// The least speed of an upload.
    pub(crate) upload_min_bytes_per_second: u64,
    /// The attachment requests served at once.
    pub(crate) max_concurrent_requests: usize,
    /// The forms of download that are taken.
    pub(crate) methods: DownloadMethods,
    /// The downloads each user is streaming.
    pub(crate) downloads: UserDownloads,
}

impl Attachments {
    pub(crate) fn new(config: &Config, api: Apis, (verifier, limits): (Verifier, Limits)) -> Self {
        Self {
            api,
            verifier,
            limits,
            max_bytes: config.attachment_max_bytes,
            upload_min_bytes_per_second: config.limits.upload_min_bytes_per_second,
            max_concurrent_requests: config.attachment_max_concurrent_requests,
            methods: config.attachment_download_methods,
            downloads: UserDownloads::new(DOWNLOADS_PER_USER),
        }
    }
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
        .route("/v1/attachments/{id}", get(download));
    let routes = resumable::mount(routes).with_state(attachments);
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
    json_error(status, &body)
}

/// An error answer with its JSON `body`: never cached, never sniffed.
fn json_error(status: StatusCode, body: &serde_json::Value) -> Response {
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
        "the upload is too large",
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

async fn upload(
    State(attachments): State<Attachments>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let claims = match authenticated(&attachments.verifier, &headers).await {
        Ok(claims) => claims,
        Err(response) => return *response,
    };
    let request = match UploadRequest::read(&headers, &claims, attachments.max_bytes) {
        Ok(request) => request,
        Err(response) => return *response,
    };
    let (parts, receiver) = mpsc::channel(4);
    // The channel is empty: the first part always fits.
    let _ = parts.try_send(request.start);
    let mut api = attachments.api.uploads.clone();
    let time = body_time(request.size, attachments.upload_min_bytes_per_second);
    let call = api.upload(taking(ReceiverStream::new(receiver), time));
    let pump = pump(body, parts, request.limit, upload_chunk);
    match driven(call, pump).await {
        Ok(Ok(reply)) => upload_file::created(&claims, reply.into_inner()),
        Ok(Err(status)) => upload_refused(&status),
        Err(response) => *response,
    }
}

/// The claims of the request's bearer token, or the answer that refuses it.
async fn authenticated(verifier: &Verifier, headers: &HeaderMap) -> Result<Claims, Box<Response>> {
    let Some(token) = bearer_token(headers) else {
        return Err(Box::new(refusal(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "an access token is required",
        )));
    };
    verify(verifier, token).await.map_err(|error| {
        Box::new(match error {
            TokenError::Invalid => refusal(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "the access token is not valid",
            ),
            TokenError::Expired => refusal(
                StatusCode::UNAUTHORIZED,
                "token_expired",
                "the access token has expired",
            ),
            TokenError::KeysUnavailable => retry_later(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "access tokens cannot be checked now; retry",
                1,
            ),
        })
    })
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
        Code::ResourceExhausted => upload_file::exhausted(status, &error),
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
            other => upload_file::refused(other),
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

async fn download(
    State(attachments): State<Attachments>,
    method: Method,
    headers: HeaderMap,
    Path(attachment): Path<String>,
    query: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Response {
    let Ok(attachment) = Uuid::parse_str(&attachment) else {
        return not_found();
    };
    let query = query.ok().map(|Query(query)| query);
    let access = match Access::read(&attachments, &headers, query).await {
        Ok(access) => access,
        Err(response) => return *response,
    };
    let request = DownloadRequest {
        attachment_id: id_bytes(attachment),
        head_only: method == Method::HEAD,
        range: requested_range(&headers),
        ..DownloadRequest::default()
    };
    let form = access.form();
    form.mark(downloaded(&attachments, access, request).await)
}

/// The answer to `request` of whoever `access` names.
async fn downloaded(
    attachments: &Attachments,
    access: Access,
    request: DownloadRequest,
) -> Response {
    let user = access.user();
    let (head, parts) = match opened(attachments, access.authorize(request)).await {
        Ok(opened) => opened,
        Err(response) => return *response,
    };
    if head.range_unsatisfiable {
        return unsatisfiable(head.total_size);
    }
    // Counted once message-svc has let the user in, so a forged `u` takes no one's place.
    let Some(place) = attachments.downloads.try_hold(user) else {
        return too_many_downloads();
    };
    sent(head, parts, place)
}

/// The head of the download `request` asks message-svc for, and the stream of its bytes.
async fn opened(
    attachments: &Attachments,
    request: DownloadRequest,
) -> Result<(DownloadHead, tonic::Streaming<DownloadPart>), Box<Response>> {
    let mut parts = match attachments
        .api
        .uploads
        .clone()
        .download(call(request))
        .await
    {
        Ok(parts) => parts.into_inner(),
        Err(status) => return Err(Box::new(download_refused(&status))),
    };
    match parts.message().await {
        Ok(Some(DownloadPart {
            part: Some(download_part::Part::Head(head)),
        })) => Ok((head, parts)),
        Ok(_) => {
            tracing::warn!("message-svc began a download without its head");
            Err(Box::new(unavailable()))
        }
        Err(status) => Err(Box::new(download_refused(&status))),
    }
}

/// The response that streams `parts` under `head`, holding `place` until it is sent.
fn sent(
    head: DownloadHead,
    parts: tonic::Streaming<DownloadPart>,
    place: DownloadPlace,
) -> Response {
    let Ok(media_type) = HeaderValue::from_str(&head.media_type) else {
        tracing::warn!("message-svc named a media type unfit for a header");
        return unavailable();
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
    let headers = download_headers(&head, media_type, max_age);
    (download_status(&head), headers, Body::from_stream(chunks)).into_response()
}

/// Whole seconds from `now` until the link expires (both µs), at least 0.
fn cache_seconds(link_expires_at: i64, now: i64) -> i64 {
    (link_expires_at.saturating_sub(now) / 1_000_000).max(0)
}

/// How long a download's body may take to send: what is left of the link's lifetime at
/// `now` (both µs), from [`MIN_BODY_TIME`] to [`MAX_DOWNLOAD_TIME`].
fn body_deadline(link_expires_at: i64, now: i64) -> Duration {
    let left = u64::try_from(link_expires_at.saturating_sub(now)).unwrap_or(0);
    Duration::from_micros(left).clamp(MIN_BODY_TIME, MAX_DOWNLOAD_TIME)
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
