//! What `POST /v1/attachments` takes from its headers and what it answers beyond image bytes.
//! That is a file's name in `Content-Disposition`, its SHA-256 in `Content-Digest` (RFC 9530),
//! the refusals that only files have, and the `201`. A request with a `Content-Disposition` is a
//! file; any other is an image.

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use push_proto::internal::v1::{UploadPart, UploadReply, UploadStart, upload_part};
use push_proto::v1::{AttachmentKind, Error, ErrorCode};
use push_proto::{id, id_bytes, remaining_bytes};
use tonic::Status;

use super::{json_error, refusal, retry_later, too_large, unavailable};
use crate::tokens::Claims;

/// The most body bytes the gateway passes on for a file, streamed to message-svc as they
/// arrive. message-svc refuses what is over the admin's own, smaller or equal, limit.
const FILE_BODY_LIMIT: u64 = 250 * 1024 * 1024;

/// An upload request read from its headers: the first part for message-svc and the most body
/// bytes to pass on.
pub(super) struct UploadRequest {
    pub(super) start: UploadPart,
    pub(super) limit: u64,
    /// The bytes of the body as declared, else the most it may have.
    pub(super) size: u64,
}

impl UploadRequest {
    /// Reads the headers of a request by `claims`. An image is limited to `image_limit`.
    pub(super) fn read(
        headers: &HeaderMap,
        claims: &Claims,
        image_limit: u64,
    ) -> Result<Self, Box<Response>> {
        let name = file_name(headers)?;
        let limit = if name.is_some() {
            FILE_BODY_LIMIT
        } else {
            image_limit
        };
        let content_length = content_length(headers)?;
        if content_length.is_some_and(|length| length > limit) {
            return Err(Box::new(too_large()));
        }
        let declared_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let kind = if name.is_some() {
            AttachmentKind::File
        } else {
            AttachmentKind::Image
        };
        let start = UploadStart {
            kind: kind.into(),
            file_name: name.unwrap_or_default(),
            content_sha256: digest(headers)?.unwrap_or_default(),
            ..UploadStart::image(
                id_bytes(claims.user),
                id_bytes(claims.device),
                claims.issued_at,
                declared_type,
                content_length,
            )
        };
        Ok(Self {
            start: UploadPart {
                part: Some(upload_part::Part::Start(start)),
            },
            limit,
            size: content_length.unwrap_or(limit),
        })
    }
}

pub(super) fn bad_request(message: &str) -> Box<Response> {
    Box::new(refusal(StatusCode::BAD_REQUEST, "bad_request", message))
}

pub(super) fn content_length(headers: &HeaderMap) -> Result<Option<u64>, Box<Response>> {
    let Some(value) = headers.get(header::CONTENT_LENGTH) else {
        return Ok(None);
    };
    match value.to_str().ok().and_then(|value| value.parse().ok()) {
        Some(length) => Ok(Some(length)),
        None => Err(bad_request("Content-Length is not a number")),
    }
}

/// The SHA-256 of `Content-Digest: sha-256=:<base64>:`; none when the header or its SHA-256
/// member is missing.
pub(super) fn digest(headers: &HeaderMap) -> Result<Option<Vec<u8>>, Box<Response>> {
    let Some(value) = headers.get("content-digest") else {
        return Ok(None);
    };
    let bad = || bad_request("Content-Digest must be sha-256=:<base64>:");
    let text = value.to_str().map_err(|_| bad())?;
    let Some(member) = text
        .split(',')
        .find_map(|member| member.trim().strip_prefix("sha-256="))
    else {
        return Ok(None);
    };
    let encoded = member
        .strip_prefix(':')
        .and_then(|member| member.strip_suffix(':'))
        .ok_or_else(bad)?;
    let bytes = STANDARD.decode(encoded).map_err(|_| bad())?;
    if bytes.len() == 32 {
        Ok(Some(bytes))
    } else {
        Err(bad())
    }
}

/// The name in `Content-Disposition` (empty when it has none); none without the header.
pub(super) fn file_name(headers: &HeaderMap) -> Result<Option<String>, Box<Response>> {
    let Some(value) = headers.get(header::CONTENT_DISPOSITION) else {
        return Ok(None);
    };
    let text = value
        .to_str()
        .map_err(|_| bad_request("Content-Disposition is not text"))?;
    Ok(Some(disposition_name(text)))
}

/// `filename*` (RFC 8187) when it decodes, else `filename`, else nothing.
fn disposition_name(value: &str) -> String {
    let parameters = parameters(value);
    let find = |name: &str| {
        parameters
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    find("filename*")
        .and_then(extended)
        .or_else(|| find("filename").map(str::to_owned))
        .unwrap_or_default()
}

/// The `name=value` parameters after the first member, names in lower case and quoted values
/// unquoted. A `;` inside quotes does not split.
fn parameters(value: &str) -> Vec<(String, String)> {
    let (mut pieces, mut current) = (Vec::new(), String::new());
    let (mut quoted, mut escaped) = (false, false);
    for character in value.chars() {
        match character {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => {
                pieces.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(character);
    }
    pieces.push(current);
    pieces
        .iter()
        .skip(1)
        .filter_map(|piece| piece.split_once('='))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), unquote(value.trim())))
        .collect()
}

fn unquote(value: &str) -> String {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return value.to_owned();
    };
    let mut text = String::new();
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' => text.extend(characters.next()),
            other => text.push(other),
        }
    }
    text
}

/// `UTF-8''percent-encoded` as RFC 8187 writes an extended value; none for another charset
/// or bytes that are not UTF-8.
fn extended(value: &str) -> Option<String> {
    let (charset, rest) = value.split_once('\'')?;
    let (_language, encoded) = rest.split_once('\'')?;
    if !charset.eq_ignore_ascii_case("utf-8") {
        return None;
    }
    let mut bytes = Vec::new();
    let mut input = encoded.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let pair = [input.next()?, input.next()?];
            bytes.push(u8::from_str_radix(std::str::from_utf8(&pair).ok()?, 16).ok()?);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

/// The `201` for a stored upload.
pub(super) fn created(claims: &Claims, reply: UploadReply) -> Response {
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
/// The answer to a refusal that message-svc made after the body arrived and that only files
/// have: a wrong or missing digest, a type that is not allowed, a blocked hash. Anything
/// else is a `422 invalid` with message-svc's words.
pub(super) fn refused(message: &str) -> Response {
    let (status, code, text) = match message {
        "digest mismatch" => (
            StatusCode::BAD_REQUEST,
            "digest_mismatch",
            "the body does not match its Content-Digest",
        ),
        "digest required" => (
            StatusCode::BAD_REQUEST,
            "digest_required",
            "a file needs a Content-Digest: sha-256=:<base64>:",
        ),
        "type not allowed" => (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "type_not_allowed",
            "files of this type are not accepted",
        ),
        "blocked content" => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "blocked_content",
            "this content is blocked",
        ),
        other => return refusal(StatusCode::UNPROCESSABLE_ENTITY, "invalid", other),
    };
    refusal(status, code, text)
}

/// A refusal for limits: `413 quota_exceeded` with the bytes that still fit when message-svc
/// says how many, else `429` for the rate limits, with when to retry.
pub(super) fn exhausted(status: &Status, error: &Error) -> Response {
    let remaining = remaining_bytes(status).filter(|_| error.code() != ErrorCode::RateLimited);
    let Some(remaining) = remaining else {
        return retry_later(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            &error.message,
            error.retry_after_s.unwrap_or(1),
        );
    };
    let body = serde_json::json!({
        "error": "quota_exceeded",
        "message": "the storage quota is full",
        "retryable": false,
        "remaining": remaining,
    });
    json_error(StatusCode::PAYLOAD_TOO_LARGE, &body)
}

#[cfg(test)]
mod tests;
