//! Image attachments (spec 2026-12-09 image attachments §3): the `Attachments` gRPC
//! service the gateway's HTTP routes call (uploads and downloads), the signed download
//! links, the attachments on `Deliver`, and the garbage collection of expired uploads.
//!
//! A link is `/v1/attachments/<uuid>?exp=<µs>&u=<user uuid>&sig=<base64url>`, where `sig`
//! is the HMAC-SHA256 of `"<uuid>|<exp µs>|<user uuid>"` under the link key. Only
//! message-svc holds the key: it issues links (`AttachmentLink`) and verifies them on
//! download, so the download needs no bearer token.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::{Stream, StreamExt, stream};
use hmac::{Hmac, Mac};
use push_credentials::{Rejected, ReloadableSecret};
use push_domain::{
    Attachment, AttachmentId, AttachmentStore, Clock, DeviceId, DomainError, DomainResult, Entry,
    EntryKind, GcReport, Messaging, Notifier, Quota, Store, UPLOAD_TTL, UserId, check_quota,
};
use push_media::{Limits, MediaError};
use push_proto::internal::v1::{
    DownloadHead, DownloadPart, DownloadRequest, UploadPart, UploadReply, attachments_server,
    download_part, upload_part,
};
use push_proto::v1::{self, AttachmentLinkReply, Deliver, ErrorCode};
use push_proto::{error_status, id, id_bytes};
use sha2::Sha256;
use tokio_util::sync::CancellationToken;
use tonic::{Code, Request, Response, Status, Streaming};
use uuid::Uuid;

use crate::convert::{deliver, domain_error, invalid, micros, parse_id};

/// The bytes of one streamed chunk, both ways.
const CHUNK: usize = 64 * 1024;
/// How often expired uploads are collected.
const GC_EVERY: Duration = Duration::from_secs(10 * 60);
/// The first collection, shortly after start-up.
const GC_FIRST: Duration = Duration::from_secs(30);

/// The link HMAC keys: the primary signs; the primary and, during a rotation, the
/// secondary verify.
pub struct LinkKeys {
    primary: Vec<u8>,
    secondary: Option<Vec<u8>>,
}

impl std::fmt::Debug for LinkKeys {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LinkKeys")
            .field("primary", &"<redacted>")
            .field("secondary", &self.secondary.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl LinkKeys {
    /// The fewest bytes of key material.
    pub const MIN_KEY_BYTES: usize = 32;

    /// The keys from their configured text: base64 of at least [`Self::MIN_KEY_BYTES`]
    /// bytes each (surrounding whitespace ignored), the secondary different from the
    /// primary. Says which one it refuses, as [`push_credentials::SecretReloader::watch`]
    /// needs.
    pub fn build(primary: &str, secondary: Option<&str>) -> Result<Self, Rejected> {
        Self::checked(primary, secondary).map_err(|(rejected, _)| rejected)
    }

    /// [`Self::build`], with the reason of a refusal (never showing the value).
    pub(crate) fn checked(
        primary: &str,
        secondary: Option<&str>,
    ) -> Result<Self, (Rejected, String)> {
        let primary = decode_key(primary).map_err(|reason| (Rejected::Primary, reason))?;
        let secondary = secondary
            .map(decode_key)
            .transpose()
            .map_err(|reason| (Rejected::Secondary, reason))?;
        if secondary.as_ref() == Some(&primary) {
            return Err((
                Rejected::Secondary,
                "must differ from the primary".to_owned(),
            ));
        }
        Ok(Self { primary, secondary })
    }

    /// The signature of a link to `attachment` for `user`, valid until `expires_at` (µs):
    /// base64url without padding of the HMAC-SHA256 under the primary key.
    pub fn sign(&self, attachment: Uuid, expires_at: i64, user: Uuid) -> String {
        let mac = mac(&self.primary, attachment, expires_at, user);
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    /// Whether `signature` signs these parts under the primary or the secondary key,
    /// compared in constant time.
    pub fn verify(&self, attachment: Uuid, expires_at: i64, user: Uuid, signature: &str) -> bool {
        let Ok(signature) = URL_SAFE_NO_PAD.decode(signature) else {
            return false;
        };
        let check = |key: &[u8]| {
            mac(key, attachment, expires_at, user)
                .verify_slice(&signature)
                .is_ok()
        };
        let primary = check(&self.primary);
        let secondary = self.secondary.as_deref().is_some_and(check);
        primary | secondary
    }
}

fn decode_key(value: &str) -> Result<Vec<u8>, String> {
    match STANDARD.decode(value.trim()) {
        Ok(key) if key.len() >= LinkKeys::MIN_KEY_BYTES => Ok(key),
        _ => Err(format!(
            "must be base64 of at least {} bytes",
            LinkKeys::MIN_KEY_BYTES
        )),
    }
}

fn mac(key: &[u8], attachment: Uuid, expires_at: i64, user: Uuid) -> Hmac<Sha256> {
    // HMAC takes a key of any length.
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("an HMAC key of any length");
    mac.update(format!("{attachment}|{expires_at}|{user}").as_bytes());
    mac
}

/// The relative reference of a link, resolved by clients against the gateway's origin.
pub fn link_path(attachment: Uuid, expires_at: i64, user: Uuid, signature: &str) -> String {
    format!("/v1/attachments/{attachment}?exp={expires_at}&u={user}&sig={signature}")
}

/// How message-svc serves attachments, when they are enabled.
#[derive(Debug, Clone)]
pub struct AttachmentSettings {
    /// The link keys, read at every link and download, so a reload applies at once.
    pub keys: ReloadableSecret<LinkKeys>,
    /// The largest upload, in bytes received.
    pub max_bytes: u64,
    /// The most pixels of an image.
    pub max_pixels: u64,
    /// The upload quotas of each user.
    pub quota: Quota,
    /// How long a link works.
    pub link_ttl: TimeDelta,
}

impl AttachmentSettings {
    /// With `keys` and the default limits: 10 MiB, 40 MP, the default quota and
    /// 5-minute links.
    pub fn new(keys: ReloadableSecret<LinkKeys>) -> Self {
        Self {
            keys,
            max_bytes: 10 * 1024 * 1024,
            max_pixels: Limits::default().max_pixels,
            quota: Quota::default(),
            link_ttl: TimeDelta::seconds(300),
        }
    }

    /// A link to `attachment` for `user`, valid for the link TTL from `now`.
    pub(crate) fn link(
        &self,
        attachment: AttachmentId,
        user: UserId,
        now: DateTime<Utc>,
    ) -> AttachmentLinkReply {
        let expires_at = micros(now + self.link_ttl);
        let signature = self.keys.current().sign(attachment.0, expires_at, user.0);
        AttachmentLinkReply {
            url: link_path(attachment.0, expires_at, user.0, &signature),
            expires_at,
        }
    }
}

/// The answer to an attachment call while attachments are not served.
pub(crate) fn not_available() -> Status {
    error_status(
        Code::FailedPrecondition,
        v1::Error {
            code: ErrorCode::NotAvailable.into(),
            message: "attachments are not available".to_owned(),
            retryable: false,
            ..v1::Error::default()
        },
    )
}

/// A refusal with a client error and a message.
fn refused(code: Code, error: ErrorCode, message: &str) -> Status {
    error_status(
        code,
        v1::Error {
            code: error.into(),
            message: message.to_owned(),
            retryable: false,
            ..v1::Error::default()
        },
    )
}

fn too_large() -> Status {
    refused(Code::OutOfRange, ErrorCode::Invalid, "too large")
}

fn media_error(error: &MediaError) -> Status {
    let message = match error {
        MediaError::UnsupportedType => "unsupported type",
        MediaError::TooManyPixels { .. } => "too many pixels",
        MediaError::TooManyFrames => "too many frames",
        MediaError::Undecodable(_) => "undecodable",
    };
    refused(Code::InvalidArgument, ErrorCode::Invalid, message)
}

fn link_refused() -> Status {
    refused(
        Code::PermissionDenied,
        ErrorCode::Rejected,
        "the link is not valid or has expired",
    )
}

fn not_found() -> Status {
    refused(
        Code::NotFound,
        ErrorCode::TargetNotFound,
        "no such attachment",
    )
}

/// The `Attachments` service: uploads and downloads for the gateway's HTTP routes. Served
/// beside `Messaging`, behind the gateway's messaging token.
pub struct AttachmentsApi<S, C, N> {
    messaging: Arc<Messaging<S, C, N>>,
    settings: Option<AttachmentSettings>,
}

impl<S, C, N> AttachmentsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// Serving attachments with `settings`; none, or a `messaging` without attachments,
    /// answers every call `FAILED_PRECONDITION` `NOT_AVAILABLE`.
    pub fn new(messaging: Arc<Messaging<S, C, N>>, settings: Option<AttachmentSettings>) -> Self {
        Self {
            messaging,
            settings,
        }
    }

    fn settings(&self) -> Result<&AttachmentSettings, Status> {
        self.settings
            .as_ref()
            .filter(|_| self.messaging.attachments_enabled())
            .ok_or_else(not_available)
    }

    /// `Upload` over any stream of parts.
    pub(crate) async fn upload_parts(
        &self,
        mut parts: impl Stream<Item = Result<UploadPart, Status>> + Unpin + Send,
    ) -> Result<UploadReply, Status> {
        let first = parts.next().await.transpose()?.and_then(|part| part.part);
        let Some(upload_part::Part::Start(start)) = first else {
            return Err(invalid("the first part must be start"));
        };
        let settings = self.settings()?;
        let user = parse_id(&start.user_id, "user_id", UserId)?;
        let device = parse_id(&start.device_id, "device_id", DeviceId)?;
        let issued_at = DateTime::from_timestamp(start.issued_at, 0)
            .ok_or_else(|| invalid("issued_at is out of range"))?;
        self.messaging
            .identify(device, user, issued_at)
            .await
            .map_err(domain_error)?;
        let store = self.messaging.attachment_store();
        // Cheap, before reading the image: a user already over quota is refused at once.
        let now = self.messaging.now();
        let usage = store.quota_usage(user, now).await.map_err(domain_error)?;
        check_quota(&usage, &settings.quota, 0, now)
            .map_err(|retry_after_s| domain_error(DomainError::RateLimited { retry_after_s }))?;
        let declared = start.content_length.unwrap_or(0);
        if declared > settings.max_bytes {
            return Err(too_large());
        }
        let mut body = Vec::with_capacity(usize::try_from(declared).unwrap_or(0));
        while let Some(part) = parts.next().await {
            match part?.part {
                Some(upload_part::Part::Chunk(chunk)) => {
                    if (body.len() + chunk.len()) as u64 > settings.max_bytes {
                        return Err(too_large());
                    }
                    body.extend_from_slice(&chunk);
                }
                Some(upload_part::Part::Start(_)) => {
                    return Err(invalid("start comes once, first"));
                }
                None => return Err(invalid("a part is empty")),
            }
        }
        let received = body.len() as u64;
        let limits = Limits {
            max_pixels: settings.max_pixels,
            ..Limits::default()
        };
        let processed = tokio::task::spawn_blocking(move || push_media::process(&body, &limits))
            .await
            .map_err(|_| Status::internal("the image could not be processed"))?
            .map_err(|error| media_error(&error))?;
        let now = self.messaging.now();
        let attachment = Attachment {
            // Random, so an id reveals nothing and cannot be guessed.
            id: AttachmentId(Uuid::new_v4()),
            uploader: user,
            conversation: None,
            message: None,
            ordinal: 0,
            media_type: processed.media_type.as_str().to_owned(),
            size: processed.data.len() as u64,
            width: processed.width,
            height: processed.height,
            sha256: processed.sha256.to_vec(),
            thumbnail: processed.thumbnail,
            created_at: now,
            claimed_at: None,
        };
        let reply = UploadReply {
            attachment_id: id_bytes(attachment.id.0),
            expires_at: micros(now + UPLOAD_TTL),
            media_type: attachment.media_type.clone(),
            size: attachment.size,
        };
        store
            .put(attachment, processed.data, &settings.quota, received, now)
            .await
            .map_err(domain_error)?;
        Ok(reply)
    }
}

type DownloadStream = Pin<Box<dyn Stream<Item = Result<DownloadPart, Status>> + Send + 'static>>;

#[tonic::async_trait]
impl<S, C, N> attachments_server::Attachments for AttachmentsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    async fn upload(
        &self,
        request: Request<Streaming<UploadPart>>,
    ) -> Result<Response<UploadReply>, Status> {
        self.upload_parts(request.into_inner())
            .await
            .map(Response::new)
    }

    type DownloadStream = DownloadStream;

    async fn download(
        &self,
        request: Request<DownloadRequest>,
    ) -> Result<Response<Self::DownloadStream>, Status> {
        let settings = self.settings()?;
        let request = request.into_inner();
        let (Ok(attachment), Ok(user)) = (id(&request.attachment_id), id(&request.user_id)) else {
            return Err(link_refused());
        };
        let signed = settings.keys.current().verify(
            attachment,
            request.expires_at,
            user,
            &request.signature,
        );
        if !signed || request.expires_at <= micros(self.messaging.now()) {
            return Err(link_refused());
        }
        let target = self
            .messaging
            .download_target(AttachmentId(attachment), UserId(user))
            .await
            .map_err(domain_error)?
            .ok_or_else(not_found)?;
        let data = self
            .messaging
            .attachment_store()
            .data(target.id)
            .await
            .map_err(domain_error)?
            .ok_or_else(not_found)?;
        let head = DownloadPart {
            part: Some(download_part::Part::Head(DownloadHead {
                media_type: target.media_type,
                size: data.len() as u64,
                link_expires_at: request.expires_at,
            })),
        };
        let chunks: Vec<DownloadPart> = data
            .chunks(CHUNK)
            .map(|chunk| DownloadPart {
                part: Some(download_part::Part::Chunk(chunk.to_vec())),
            })
            .collect();
        let parts = std::iter::once(head).chain(chunks).map(Ok);
        Ok(Response::new(Box::pin(stream::iter(parts))))
    }
}

/// An attachment as clients receive it on `Deliver`.
fn wire(attachment: Attachment) -> v1::Attachment {
    v1::Attachment {
        attachment_id: id_bytes(attachment.id.0),
        media_type: attachment.media_type,
        size: attachment.size,
        width: attachment.width,
        height: attachment.height,
        thumbnail: attachment.thumbnail,
        sha256: attachment.sha256,
    }
}

/// `entries` as clients receive them, each message with its attachments, read in one
/// batch. Deleted entries carry none.
pub(crate) async fn delivers<S, C, N>(
    messaging: &Messaging<S, C, N>,
    entries: Vec<Entry>,
) -> Result<Vec<Deliver>, Status>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    let messages: Vec<_> = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::Message && entry.deleted_at.is_none())
        .map(|entry| entry.message_id)
        .collect();
    let mut attachments: HashMap<_, Vec<Attachment>> = messaging
        .attachments_for(&messages)
        .await
        .map_err(domain_error)?;
    Ok(entries
        .into_iter()
        .map(|entry| {
            let found = if entry.deleted_at.is_none() {
                attachments.remove(&entry.message_id).unwrap_or_default()
            } else {
                Vec::new()
            };
            let mut delivered = deliver(entry);
            delivered.attachments = found.into_iter().map(wire).collect();
            delivered
        })
        .collect())
}

/// One collection of expired uploads and old quota rows, logged.
pub async fn collect_garbage<S, C, N>(messaging: &Messaging<S, C, N>) -> DomainResult<GcReport>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    let report = messaging
        .attachment_store()
        .collect_garbage(messaging.now())
        .await?;
    if report == GcReport::default() {
        tracing::debug!("no attachment garbage to collect");
    } else {
        tracing::info!(
            uploads = report.uploads,
            log_rows = report.log_rows,
            "expired attachment uploads collected"
        );
    }
    Ok(report)
}

/// Collects attachment garbage shortly after start-up, then every 10 minutes, until
/// `shutdown`.
pub async fn run_garbage_collection<S, C, N>(
    messaging: Arc<Messaging<S, C, N>>,
    shutdown: CancellationToken,
) where
    S: Store,
    C: Clock,
    N: Notifier,
{
    let mut wait = GC_FIRST;
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
        if let Err(error) = collect_garbage(&messaging).await {
            tracing::warn!(%error, "collecting attachment garbage failed");
        }
        wait = GC_EVERY;
    }
}

#[cfg(test)]
mod tests;
