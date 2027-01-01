//! Image attachments (docs/attachments.md): the images an app sends, the metadata and
//! thumbnails messages carry, and the gateway's HTTP side, where images are uploaded
//! (`POST /v1/attachments`) and downloaded with the access token. An app that needs a plain
//! URL asks for a short-lived signed link.
//!
//! The outbox uploads a message's images before it sends the message: each finished upload
//! is recorded, so a restart never uploads an image twice, and the message is sent with
//! the same `client_msg_id` on every attempt, so it is stored once.

use std::time::Duration;

use push_domain::{AttachmentId, MAX_ATTACHMENTS_PER_MESSAGE};
use push_proto::v1;
use reqwest::header;
use serde::Deserialize;
use uuid::Uuid;

use crate::SdkError;
use crate::files::{AttachmentKind, ScanState};
use crate::model::Redacted;

/// The largest image the SDK takes: the gateway's default limit.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// The image types the server takes.
pub const IMAGE_MEDIA_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// How long a request may take, and the least time of an upload.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The speed in bytes a second at which an upload still ends in time: the server's default.
const SLOWEST_UPLOAD: u64 = 8 * 1024;
/// The most time of one upload: the server takes a body for as long at most.
const MAX_UPLOAD_TIME: Duration = Duration::from_secs(55 * 60);

/// How long a download may go without a byte before it fails: a large file on a slow link
/// takes as long as it takes, but a stalled one must end.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// An image to send. The server recognises the type from the bytes; `media_type` must
/// still be one of [`IMAGE_MEDIA_TYPES`].
#[derive(Clone, PartialEq, Eq)]
pub struct ImageUpload {
    pub bytes: Vec<u8>,
    pub media_type: String,
}

impl std::fmt::Debug for ImageUpload {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ImageUpload")
            .field("bytes", &Redacted(self.bytes.len()))
            .field("media_type", &self.media_type)
            .finish()
    }
}

/// An attachment of a message: what the server tells about it, with a thumbnail to show
/// at once for an image. The full bytes come with [`crate::Client::download_attachment`].
#[derive(Clone, PartialEq, Eq)]
pub struct AttachmentInfo {
    pub id: AttachmentId,
    /// `image/png`, `image/jpeg`, `image/webp` or `image/gif` for an image; the detected
    /// type of a file.
    pub media_type: String,
    /// Bytes of the stored attachment.
    pub size: u64,
    /// Pixels of the upright image; zero for a file.
    pub width: u32,
    pub height: u32,
    /// A WebP or JPEG image (its first bytes tell), its longest side at most 160 px; empty
    /// for a file.
    pub thumbnail: Vec<u8>,
    /// The SHA-256 of the stored bytes: 32 bytes.
    pub sha256: Vec<u8>,
    pub kind: AttachmentKind,
    /// The cleaned display name of a file; empty for an image.
    pub file_name: String,
    /// A file waiting for its scan is not downloadable yet.
    pub scan_state: ScanState,
}

impl Default for AttachmentInfo {
    /// An empty image under the nil id: for tests that fill in what they look at.
    fn default() -> Self {
        Self {
            id: AttachmentId(Uuid::nil()),
            media_type: String::new(),
            size: 0,
            width: 0,
            height: 0,
            thumbnail: Vec::new(),
            sha256: Vec::new(),
            kind: AttachmentKind::Image,
            file_name: String::new(),
            scan_state: ScanState::None,
        }
    }
}

impl AttachmentInfo {
    /// `None` when its id is not an id.
    pub(crate) fn from_wire(attachment: &v1::Attachment) -> Option<Self> {
        Some(Self {
            id: AttachmentId(Uuid::from_slice(&attachment.attachment_id).ok()?),
            media_type: attachment.media_type.clone(),
            size: attachment.size,
            width: attachment.width,
            height: attachment.height,
            thumbnail: attachment.thumbnail.clone(),
            sha256: attachment.sha256.clone(),
            kind: AttachmentKind::from_wire(attachment.kind()),
            file_name: attachment.file_name.clone(),
            scan_state: ScanState::from_wire(attachment.scan_state()),
        })
    }
}

impl std::fmt::Debug for AttachmentInfo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AttachmentInfo")
            .field("id", &self.id)
            .field("media_type", &self.media_type)
            .field("size", &self.size)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("thumbnail", &Redacted(self.thumbnail.len()))
            .field("kind", &self.kind)
            .field("file_name", &Redacted(self.file_name.len()))
            .field("scan_state", &self.scan_state)
            .finish_non_exhaustive()
    }
}

/// A link to a full image: anyone holding it can fetch the image until `expires_at`, with
/// no token, so it is never logged (`Debug` shows its length only).
#[derive(Clone, PartialEq, Eq)]
pub struct AttachmentLink {
    /// Absolute: the gateway's HTTP origin and the signed path.
    pub url: String,
    /// Microseconds since the Unix epoch, by the server's clock.
    pub expires_at: i64,
}

impl std::fmt::Debug for AttachmentLink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AttachmentLink")
            .field("url", &Redacted(self.url.len()))
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Refuses what the server would: no image or more than four, a type it does not take, an
/// empty image or one over the connection's advertised limit (the legacy
/// [`MAX_IMAGE_BYTES`] when unknown).
pub(crate) fn check_images(images: &[ImageUpload], max_bytes: u64) -> Result<(), SdkError> {
    if images.is_empty() || images.len() > MAX_ATTACHMENTS_PER_MESSAGE {
        return Err(SdkError::Invalid(format!(
            "a message carries 1 to {MAX_ATTACHMENTS_PER_MESSAGE} images"
        )));
    }
    for image in images {
        if !IMAGE_MEDIA_TYPES.contains(&image.media_type.as_str()) {
            return Err(SdkError::Invalid(format!(
                "images are {}",
                IMAGE_MEDIA_TYPES.join(", ")
            )));
        }
        if image.bytes.is_empty() || image.bytes.len() as u64 > max_bytes {
            return Err(SdkError::Invalid(format!(
                "an image has 1 to {max_bytes} bytes"
            )));
        }
    }
    Ok(())
}

/// An HTTP answer other than success, or no answer at all (`status` `None`).
#[derive(Debug)]
pub(crate) struct Failure {
    status: Option<u16>,
    code: String,
    message: String,
    retry_after_s: Option<u32>,
}

impl Failure {
    pub fn network(error: reqwest::Error) -> Self {
        Self::local(error.without_url().to_string())
    }

    pub fn local(message: String) -> Self {
        Self {
            status: None,
            code: "network".to_owned(),
            message,
            retry_after_s: None,
        }
    }

    /// A file that cannot be uploaded as it is: missing, unreadable or changed.
    pub fn unreadable(message: &str) -> Self {
        Self {
            status: Some(400),
            code: "file_unreadable".to_owned(),
            message: message.to_owned(),
            retry_after_s: None,
        }
    }

    #[cfg(test)]
    pub fn with_status(status: u16, code: &str, retry_after_s: Option<u32>) -> Self {
        Self {
            status: Some(status),
            code: code.to_owned(),
            message: String::new(),
            retry_after_s,
        }
    }

    pub fn status(&self) -> Option<u16> {
        self.status
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn retry_after_s(&self) -> Option<u32> {
        self.retry_after_s
    }

    /// The access token was refused as expired: a refresh may fix it.
    pub fn token_expired(&self) -> bool {
        self.status == Some(401) && matches!(self.code.as_str(), "invalid_token" | "token_expired")
    }

    /// The server takes no access token for a download: it has that form switched off, or it is
    /// older than it and refuses the request as a link without its signature.
    pub fn wants_link(&self) -> bool {
        self.link_refused() || (self.status == Some(403) && self.code == "download_method_off")
    }

    /// The link expired, or the key that signed it was rotated.
    pub fn link_refused(&self) -> bool {
        self.status == Some(403) && self.code == "forbidden"
    }

    pub fn into_error(self) -> SdkError {
        match self.status {
            None => SdkError::Network(self.message),
            Some(status) => SdkError::Server {
                code: self.code,
                message: self.message,
                retryable: matches!(status, 408 | 429 | 502..=504),
                retry_after_s: self.retry_after_s,
                action_id: None,
            },
        }
    }
}

/// A finished upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Uploaded {
    pub id: AttachmentId,
    /// When the unclaimed upload expires, in microseconds by the server's clock.
    pub expires_at: i64,
}

/// The gateway's HTTP routes, on the origin of its WebSocket (`https://host` for
/// `wss://host/v1/socket`).
#[derive(Clone)]
pub(crate) struct AttachmentApi {
    http: reqwest::Client,
    origin: String,
    host: Option<String>,
    idle: Duration,
}

/// How long an upload of `bytes` may take.
pub(crate) fn upload_time(bytes: usize) -> Duration {
    Duration::from_secs(bytes as u64 / SLOWEST_UPLOAD).clamp(TRANSFER_TIMEOUT, MAX_UPLOAD_TIME)
}

impl AttachmentApi {
    pub fn new(socket_url: &str, host: Option<&str>) -> Result<Self, SdkError> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .no_proxy()
            .build()
            .map_err(|error| SdkError::Network(error.to_string()))?;
        Ok(Self {
            http,
            origin: http_origin(socket_url)?,
            host: host.map(str::to_owned),
            idle: IDLE_TIMEOUT,
        })
    }

    /// `relative` (`/v1/attachments/…`) on the gateway's origin.
    pub fn absolute(&self, relative: &str) -> String {
        format!("{}{relative}", self.origin)
    }

    /// A request with no total time limit: a download is limited by [Self::idle] instead.
    pub(crate) fn stream_request(
        &self,
        method: reqwest::Method,
        url: &str,
    ) -> reqwest::RequestBuilder {
        let request = self.http.request(method, url);
        match &self.host {
            Some(host) => request.header(header::HOST, host),
            None => request,
        }
    }

    pub(crate) fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        self.stream_request(method, url).timeout(TRANSFER_TIMEOUT)
    }

    /// How long a download may go without a byte.
    pub(crate) fn idle(&self) -> Duration {
        self.idle
    }

    #[cfg(test)]
    pub(crate) fn with_idle(mut self, idle: Duration) -> Self {
        self.idle = idle;
        self
    }

    /// `POST /v1/attachments`.
    pub async fn upload(
        &self,
        access_token: &str,
        media_type: &str,
        bytes: Vec<u8>,
    ) -> Result<Uploaded, Failure> {
        let url = self.absolute("/v1/attachments");
        let response = self
            .request(reqwest::Method::POST, &url)
            .bearer_auth(access_token)
            .header(header::CONTENT_TYPE, media_type)
            .timeout(upload_time(bytes.len()))
            .body(bytes)
            .send()
            .await
            .map_err(Failure::network)?;
        created(response).await
    }
}

/// The `201` of an upload, or why it was refused.
pub(crate) async fn created(response: reqwest::Response) -> Result<Uploaded, Failure> {
    #[derive(Deserialize)]
    struct Answer {
        attachment_id: Uuid,
        expires_at: i64,
    }
    if response.status() != reqwest::StatusCode::CREATED {
        return Err(refusal(response).await);
    }
    let body = response.bytes().await.map_err(Failure::network)?;
    let answer: Answer = serde_json::from_slice(&body).map_err(|_| {
        Failure::local("the gateway answered an upload in an unexpected form".to_owned())
    })?;
    Ok(Uploaded {
        id: AttachmentId(answer.attachment_id),
        expires_at: answer.expires_at,
    })
}

/// The HTTP origin serving a WebSocket URL: `https` for `wss`, `http` for `ws`.
fn http_origin(socket_url: &str) -> Result<String, SdkError> {
    let mut url = reqwest::Url::parse(socket_url)
        .map_err(|error| SdkError::Invalid(format!("socket_url: {error}")))?;
    let scheme = match url.scheme() {
        "wss" => "https",
        "ws" => "http",
        _ => {
            return Err(SdkError::Invalid(
                "socket_url must be a wss:// URL".to_owned(),
            ));
        }
    };
    url.set_scheme(scheme)
        .map_err(|()| SdkError::Invalid("socket_url has no HTTP origin".to_owned()))?;
    Ok(url.origin().ascii_serialization())
}

/// The gateway's `{"error", "message"}`, or the status alone for any other body. The body
/// is never quoted otherwise.
pub(crate) async fn refusal(response: reqwest::Response) -> Failure {
    refusal_within(response, IDLE_TIMEOUT).await
}

/// [`refusal`] for a response with no total time limit (a download): an error body that
/// stalls for `idle` is read as empty, so the status still decides.
pub(crate) async fn refusal_within(response: reqwest::Response, idle: Duration) -> Failure {
    #[derive(Deserialize)]
    struct ErrorBody {
        error: String,
        #[serde(default)]
        message: String,
    }
    let status = response.status();
    let retry_after_s = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok());
    let body = tokio::time::timeout(idle, response.bytes()).await;
    let body = body.ok().and_then(Result::ok).unwrap_or_default();
    let (code, message) = match serde_json::from_slice::<ErrorBody>(&body) {
        Ok(body) => (body.error, body.message),
        Err(_) => (
            format!("http_{}", status.as_u16()),
            format!("the gateway answered {status}"),
        ),
    };
    Failure {
        status: Some(status.as_u16()),
        code,
        message,
        retry_after_s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_body_gets_time_on_a_slow_connection() {
        assert_eq!(upload_time(1000), TRANSFER_TIMEOUT);
        // A chunk of 8 MiB at 8 KiB a second, and never more than the server waits.
        assert_eq!(upload_time(8 << 20), Duration::from_secs(1024));
        assert_eq!(upload_time(100 << 20), MAX_UPLOAD_TIME);
    }

    #[test]
    fn the_http_origin_is_the_sockets() {
        assert_eq!(
            http_origin("wss://push.example/v1/socket").unwrap(),
            "https://push.example"
        );
        assert_eq!(
            http_origin("ws://127.0.0.1:8080/v1/socket").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            http_origin("wss://push.example:8443/v1/socket").unwrap(),
            "https://push.example:8443"
        );
        assert!(http_origin("https://push.example").is_err());
    }
}
