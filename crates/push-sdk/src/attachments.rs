//! Image attachments (docs/attachments.md): the images an app sends, the metadata and
//! thumbnails messages carry, and the gateway's HTTP side, where images are uploaded
//! (`POST /v1/attachments` with the access token) and downloaded through short-lived
//! signed links.
//!
//! The outbox uploads a message's images before it sends the message: each finished upload
//! is recorded, so a restart never uploads an image twice, and the message is sent with
//! the same `client_msg_id` on every attempt, so it is stored once.

use std::sync::Arc;
use std::time::Duration;

use push_domain::{AttachmentId, ClientMsgId, MAX_ATTACHMENTS_PER_MESSAGE};
use push_proto::v1;
use reqwest::header;
use serde::Deserialize;
use uuid::Uuid;

use crate::SdkError;
use crate::credentials::Credentials;
use crate::engine::Shared;
use crate::model::Redacted;

/// The largest image the SDK takes: the gateway's default limit.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// The image types the server takes.
pub const IMAGE_MEDIA_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// The most a download may bring when the image's size is not known: the largest upload a
/// gateway can be configured to take.
const MAX_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;

/// How long an upload or a download may take: the gateway's own deadline for an upload.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5 * 60);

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

/// An image attached to a message: what the server tells about it, with a thumbnail to
/// show at once. The full image comes with [`crate::Client::download_attachment`].
#[derive(Clone, PartialEq, Eq)]
pub struct AttachmentInfo {
    pub id: AttachmentId,
    /// `image/png`, `image/jpeg`, `image/webp` or `image/gif`.
    pub media_type: String,
    /// Bytes of the stored image.
    pub size: u64,
    /// Pixels of the upright image.
    pub width: u32,
    pub height: u32,
    /// A WebP image, its longest side at most 160 px.
    pub thumbnail: Vec<u8>,
    /// The SHA-256 of the stored image: 32 bytes.
    pub sha256: Vec<u8>,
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
    fn network(error: reqwest::Error) -> Self {
        Self::local(error.without_url().to_string())
    }

    fn local(message: String) -> Self {
        Self {
            status: None,
            code: "network".to_owned(),
            message,
            retry_after_s: None,
        }
    }

    pub fn status(&self) -> Option<u16> {
        self.status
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
}

impl AttachmentApi {
    pub fn new(socket_url: &str, host: Option<&str>) -> Result<Self, SdkError> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TRANSFER_TIMEOUT)
            .no_proxy()
            .build()
            .map_err(|error| SdkError::Network(error.to_string()))?;
        Ok(Self {
            http,
            origin: http_origin(socket_url)?,
            host: host.map(str::to_owned),
        })
    }

    /// `relative` (`/v1/attachments/…`) on the gateway's origin.
    pub fn absolute(&self, relative: &str) -> String {
        format!("{}{relative}", self.origin)
    }

    fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method, url);
        match &self.host {
            Some(host) => request.header(header::HOST, host),
            None => request,
        }
    }

    /// `POST /v1/attachments`.
    pub async fn upload(
        &self,
        access_token: &str,
        media_type: &str,
        bytes: Vec<u8>,
    ) -> Result<Uploaded, Failure> {
        #[derive(Deserialize)]
        struct Answer {
            attachment_id: Uuid,
            expires_at: i64,
        }
        let url = self.absolute("/v1/attachments");
        let response = self
            .request(reqwest::Method::POST, &url)
            .bearer_auth(access_token)
            .header(header::CONTENT_TYPE, media_type)
            .body(bytes)
            .send()
            .await
            .map_err(Failure::network)?;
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

    /// Fetches a link's image: at most `max` bytes, or [`MAX_DOWNLOAD_BYTES`].
    pub async fn download(&self, url: &str, max: Option<u64>) -> Result<Vec<u8>, Failure> {
        let max = max.unwrap_or(MAX_DOWNLOAD_BYTES);
        let mut response = self
            .request(reqwest::Method::GET, url)
            .send()
            .await
            .map_err(Failure::network)?;
        if !response.status().is_success() {
            return Err(refusal(response).await);
        }
        let too_large = || Failure::local("the image is larger than announced".to_owned());
        if response.content_length().is_some_and(|length| length > max) {
            return Err(too_large());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(Failure::network)? {
            if (bytes.len() + chunk.len()) as u64 > max {
                return Err(too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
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
async fn refusal(response: reqwest::Response) -> Failure {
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
    let body = response.bytes().await.unwrap_or_default();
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

/// How uploading a message's images went.
#[derive(Debug)]
pub(crate) enum UploadOutcome {
    /// Every image has an upload (or the message is gone).
    Done,
    /// Try again later: after `retry_after_s` when the server said so.
    Retry { retry_after_s: Option<u32> },
    /// The server refused an image for good: the message cannot be sent.
    Failed(SdkError),
}

const RETRY: UploadOutcome = UploadOutcome::Retry {
    retry_after_s: None,
};

/// Uploads the images of outbox entry `id` that have no upload yet, recording each one as
/// it finishes.
pub(crate) async fn upload_pending(
    shared: Arc<Shared>,
    credentials: Arc<Credentials>,
    api: AttachmentApi,
    id: ClientMsgId,
) -> UploadOutcome {
    let pending = shared.store().outbox_images(id);
    let pending = match pending {
        Ok(pending) => pending,
        Err(error) => {
            tracing::warn!(code = error.code(), "could not read the images to upload");
            return RETRY;
        }
    };
    for image in pending.into_iter().filter(|image| image.upload.is_none()) {
        let held = shared.store().outbox_image_bytes(id, image.ordinal);
        let (media_type, bytes) = match held {
            Ok(Some(held)) => held,
            // Taken back meanwhile.
            Ok(None) => return UploadOutcome::Done,
            Err(error) => {
                tracing::warn!(code = error.code(), "could not read an image to upload");
                return RETRY;
            }
        };
        let uploaded = match upload_one(&credentials, &api, &media_type, bytes).await {
            Ok(uploaded) => uploaded,
            Err(outcome) => return outcome,
        };
        let recorded =
            shared
                .store()
                .set_upload(id, image.ordinal, uploaded.id, uploaded.expires_at);
        if let Err(error) = recorded {
            tracing::warn!(code = error.code(), "could not record an upload");
            return RETRY;
        }
    }
    UploadOutcome::Done
}

async fn upload_one(
    credentials: &Credentials,
    api: &AttachmentApi,
    media_type: &str,
    bytes: Vec<u8>,
) -> Result<Uploaded, UploadOutcome> {
    let mut refreshed = false;
    loop {
        // Signed out meanwhile: the connection ends and reports it.
        let session = credentials.fresh().await.map_err(|_| RETRY)?;
        let failure = match api
            .upload(&session.access_token, media_type, bytes.clone())
            .await
        {
            Ok(uploaded) => return Ok(uploaded),
            Err(failure) => failure,
        };
        let expired = matches!(failure.code.as_str(), "invalid_token" | "token_expired");
        if failure.status == Some(401) && expired && !refreshed {
            refreshed = true;
            let _ = credentials.refresh(&session.access_token).await;
            continue;
        }
        tracing::info!(
            status = ?failure.status,
            code = failure.code,
            "an image upload failed"
        );
        return Err(match failure.status {
            Some(400 | 413 | 415 | 422) => UploadOutcome::Failed(failure.into_error()),
            Some(404) => UploadOutcome::Failed(SdkError::Server {
                code: "not_available".to_owned(),
                message: "the server does not take attachments".to_owned(),
                retryable: false,
                retry_after_s: None,
                action_id: None,
            }),
            Some(408 | 429 | 503) => UploadOutcome::Retry {
                retry_after_s: failure.retry_after_s,
            },
            // A network error, a token refused again (the connection finds out why), a
            // device not ready, or the server's own trouble.
            _ => RETRY,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
