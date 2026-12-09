//! The HTTP attachment routes (image attachments design §2), mounted beside `/v1/socket`
//! when `PUSH_ATTACHMENTS_ENABLED=true`:
//!
//! - `POST /v1/attachments` streams an image to message-svc's `Attachments/Upload` on
//!   behalf of the device of a bearer access token, and answers
//!   `201 {"attachment_id", "expires_at"}`.
//! - `GET /v1/attachments/{id}?exp&u&sig` streams an attachment back from
//!   `Attachments/Download`. It takes no token: message-svc checks the link's signature.
//!
//! Errors are JSON `{"error": "<code>", "message": "..."}`. Tokens, signatures and image
//! bytes are never logged.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use push_proto::internal::v1::attachments_client::AttachmentsClient;
use push_proto::internal::v1::{
    DownloadPart, DownloadRequest, UploadPart, UploadStart, download_part, upload_part,
};
use push_proto::v1::ErrorCode;
use push_proto::{error_from_status, id, id_bytes};
use tokio::sync::mpsc;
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

/// What the routes need.
#[derive(Clone)]
pub(crate) struct Attachments {
    pub(crate) api: AttachmentsApi,
    pub(crate) verifier: Verifier,
    /// The largest upload body, in bytes.
    pub(crate) max_bytes: u64,
}

/// The two routes. The upload route has no body limit of axum's: it counts the bytes
/// itself.
pub(crate) fn router(attachments: Attachments) -> Router {
    Router::new()
        .route(
            "/v1/attachments",
            post(upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/v1/attachments/{id}", get(download))
        .with_state(attachments)
}

/// An error answer: never cached, never sniffed.
fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    let body = serde_json::json!({ "error": code, "message": message });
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

/// The HTTP answer to an upload message-svc refused.
fn upload_refused(status: &tonic::Status) -> Response {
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
    let chunks = parts.map(|part| match part {
        Ok(DownloadPart {
            part: Some(download_part::Part::Chunk(chunk)),
        }) => Ok(Bytes::from(chunk)),
        Ok(_) => Err(std::io::Error::other("an unexpected part in a download")),
        Err(status) => Err(std::io::Error::other(status)),
    });
    let max_age = cache_seconds(head.link_expires_at, unix_micros());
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

fn unix_micros() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_micros() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
