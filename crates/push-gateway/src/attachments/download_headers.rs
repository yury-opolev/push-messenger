//! The headers of a download. A file is never shown by the browser: it is an attachment in a
//! sandbox that nothing caches. An image is shown inline and cached until its link expires.
//! Both carry the SHA-256 of the bytes, so a client can check what it received.

use std::fmt::Write as _;

use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use push_proto::internal::v1::DownloadHead;
use push_proto::v1::AttachmentKind;

const IMAGE_POLICY: &str = "default-src 'none'; img-src 'self'";
const FILE_POLICY: &str = "sandbox; default-src 'none'";
const SHA256_BYTES: usize = 32;

/// The headers for `head`, whose body is of `media_type` and may be cached for `max_age`
/// seconds when it is an image.
pub(super) fn download_headers(
    head: &DownloadHead,
    media_type: HeaderValue,
    max_age: i64,
) -> HeaderMap {
    let file = head.kind() != AttachmentKind::Image;
    let (disposition, policy, cache) = if file {
        (
            content_disposition(&head.file_name),
            FILE_POLICY,
            "private, no-store".to_owned(),
        )
    } else {
        (
            "inline".to_owned(),
            IMAGE_POLICY,
            format!("private, max-age={max_age}"),
        )
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, media_type);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(head.size));
    headers.insert(
        header::CONTENT_DISPOSITION,
        text(&disposition, "attachment"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(policy),
    );
    headers.insert(header::CACHE_CONTROL, text(&cache, "private, no-store"));
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-site"),
    );
    add_digests(&mut headers, &head.sha256);
    headers
}

/// `Content-Digest` and `Repr-Digest` (RFC 9530): the same, as the whole body is sent.
fn add_digests(headers: &mut HeaderMap, sha256: &[u8]) {
    if sha256.len() != SHA256_BYTES {
        return;
    }
    let digest = format!("sha-256=:{}:", STANDARD.encode(sha256));
    for name in ["content-digest", "repr-digest"] {
        headers.insert(HeaderName::from_static(name), text(&digest, ""));
    }
}

fn text(value: &str, otherwise: &'static str) -> HeaderValue {
    HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static(otherwise))
}

/// `attachment` with `name` twice: quoted, with every character that is not printable ASCII
/// replaced for clients that read only that one, and as the RFC 8187 `filename*` that carries
/// the exact name.
fn content_disposition(name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && !matches!(c, '"' | '\\') || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests;
