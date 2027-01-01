//! Reading an upload: who may send it and how much, its body, and the storage it ends in,
//! for images and files alike.

use futures_util::{Stream, StreamExt, stream};
use prost::bytes::Bytes;
use push_domain::attachments::BlobRecord;
use push_domain::{
    Attachment, AttachmentId, DeviceId, DomainError, FileMeta, FileUpload, Quota, ScanState, Store,
    UPLOAD_TTL, UploadSessionId, UserId, check_quota,
};
use push_media::Limits;
use push_proto::id_bytes;
use push_proto::internal::v1::{UploadPart, UploadReply, UploadStart, upload_part};
use push_proto::v1::AttachmentKind;
use sha2::{Digest, Sha256};
use tokio::sync::OwnedSemaphorePermit;
use tonic::Status;
use uuid::Uuid;

use super::file_upload::check_digest;
use super::pace::Pace;
use super::receipt::{Arriving, Receipt};
use super::slots::UploadSlot;
use super::*;

/// What a started upload may use: its user, its limits and the slots it holds until dropped.
pub(super) struct Admitted {
    pub(super) user: UserId,
    pub(super) quota: Quota,
    max_bytes: u64,
    _slot: UploadSlot,
    _buffer: OwnedSemaphorePermit,
}

/// A checked upload, ready to store: its row, its file side and its bytes.
pub(super) struct Stored {
    pub(super) attachment: Attachment,
    pub(super) meta: FileMeta,
    pub(super) body: Bytes,
    pub(super) received: u64,
}

/// An upload whose bytes are written, ready for its row.
pub(super) struct Written {
    pub(super) attachment: Attachment,
    pub(super) blob: BlobRecord,
    pub(super) meta: FileMeta,
    pub(super) received: u64,
    /// The upload session the file completes, closed with its row.
    pub(super) session: Option<UploadSessionId>,
}

impl<S, C, N> AttachmentsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// `Upload` over any stream of parts.
    pub(crate) async fn upload_parts(
        &self,
        mut parts: impl Stream<Item = Result<UploadPart, Status>> + Unpin + Send + 'static,
    ) -> Result<UploadReply, Status> {
        let first = parts.next().await.transpose()?.and_then(|part| part.part);
        let Some(upload_part::Part::Start(start)) = first else {
            return Err(invalid("the first part must be start"));
        };
        let admitted = self.admit(&start).await?;
        let arriving = Arriving::Upload(admitted.user, kind(&start));
        let receipt = Receipt::new(&self.messaging, arriving);
        let pace = Pace::from(self.settings()?.files.receiving);
        let parts = pace.keep(parts, receipt.received());
        let result = self.receive(&start, &admitted, parts).await;
        receipt.settle(&result, |_| true).await;
        result
    }

    /// Takes the body of an admitted upload and stores it.
    async fn receive(
        &self,
        start: &UploadStart,
        admitted: &Admitted,
        parts: impl Stream<Item = Result<UploadPart, Status>> + Unpin + Send + 'static,
    ) -> Result<UploadReply, Status> {
        if start.kind() == AttachmentKind::File {
            return self.upload_file(start, admitted, parts).await;
        }
        let body = collect(parts, start.content_length, admitted.max_bytes).await?;
        self.accept_image(start, admitted, body).await
    }

    /// The user of `start`, when their device is known and files are on if `start` is one.
    pub(in crate::attachments) async fn identify_caller(
        &self,
        start: &UploadStart,
    ) -> Result<UserId, Status> {
        let settings = self.settings()?;
        if start.kind() == AttachmentKind::File && !settings.files.enabled {
            return Err(not_available());
        }
        self.signed_in(&start.user_id, &start.device_id, start.issued_at)
            .await
    }

    /// The user of an access token issued at `issued_at` (seconds), when `Identify` would
    /// take their device.
    pub(in crate::attachments) async fn signed_in(
        &self,
        user: &[u8],
        device: &[u8],
        issued_at: i64,
    ) -> Result<UserId, Status> {
        let user = parse_id(user, "user_id", UserId)?;
        let device = parse_id(device, "device_id", DeviceId)?;
        let issued_at = DateTime::from_timestamp(issued_at, 0)
            .ok_or_else(|| invalid("issued_at is out of range"))?;
        self.messaging
            .identify(device, user, issued_at)
            .await
            .map_err(domain_error)?;
        Ok(user)
    }

    /// Checks who sends the upload and holds its slots: one of the account and of the person
    /// behind it, and one of the places of the process for its kind, so the memory for bodies stays bounded whatever the
    /// number of users. An upload over the limits of its user, as far as its declared length
    /// tells, is refused before any of the body is read.
    async fn admit(&self, start: &UploadStart) -> Result<Admitted, Status> {
        let admitted = self.hold(start).await?;
        let length = start.content_length.unwrap_or(0);
        if length > admitted.max_bytes {
            return Err(too_large());
        }
        let now = self.messaging.now();
        let usage = (self.messaging.attachment_store())
            .quota_usage(admitted.user, now)
            .await
            .map_err(domain_error)?;
        check_quota(&usage, &admitted.quota, length, now)
            .map_err(|retry_after_s| domain_error(DomainError::RateLimited { retry_after_s }))?;
        if start.kind() == AttachmentKind::File {
            self.check_file_day(usage.file_bytes_last_day, length)?;
        }
        Ok(admitted)
    }

    /// Refuses `incoming` file bytes that are over the bytes of the day, of which `received`
    /// are used.
    pub(in crate::attachments) fn check_file_day(
        &self,
        received: u64,
        incoming: u64,
    ) -> Result<(), Status> {
        let files = &self.settings()?.files;
        (files.storage)
            .check_file_day(received, incoming, files.max_bytes)
            .map_err(domain_error)
    }

    /// Who sends `start`, with the slots that they hold. The limits per hour and day are not
    /// asked: a session passed them when it opened.
    pub(in crate::attachments) async fn hold(
        &self,
        start: &UploadStart,
    ) -> Result<Admitted, Status> {
        let settings = self.settings()?;
        let file = start.kind() == AttachmentKind::File;
        let user = self.identify_caller(start).await?;
        let rate_limited = || domain_error(DomainError::RateLimited { retry_after_s: 1 });
        let person = self.messaging.person_of(user).await;
        let person = person.map_err(domain_error)?;
        let slot = self.uploads.try_acquire(user, person, kind(start));
        let slot = slot.ok_or_else(rate_limited)?;
        let (buffers, quota, max_bytes) = if file {
            (
                &self.file_buffers,
                file_quota(settings),
                settings.files.max_bytes,
            )
        } else {
            (&self.buffers, settings.quota, settings.max_bytes)
        };
        let buffer = Arc::clone(buffers)
            .try_acquire_owned()
            .map_err(|_| rate_limited())?;
        Ok(Admitted {
            user,
            quota,
            max_bytes,
            _slot: slot,
            _buffer: buffer,
        })
    }

    /// Re-encodes an image, checks the digest the client sent when it sent one, and stores
    /// the result with the digest of the upload beside its own.
    async fn accept_image(
        &self,
        start: &UploadStart,
        admitted: &Admitted,
        body: Vec<u8>,
    ) -> Result<UploadReply, Status> {
        let settings = self.settings()?;
        let received = body.len() as u64;
        let limits = Limits {
            max_pixels: settings.max_pixels,
            ..Limits::default()
        };
        let (processed, original) = self
            .decodes
            .run(move || {
                let original = Sha256::digest(&body).to_vec();
                (push_media::process(&body, &limits), original)
            })
            .await?;
        let processed = processed.map_err(|error| media_error(&error))?;
        check_digest(start, &original, received, false)?;
        let attachment = Attachment {
            // Random, so an id reveals nothing and cannot be guessed.
            id: AttachmentId(Uuid::new_v4()),
            uploader: admitted.user,
            conversation: None,
            message: None,
            ordinal: 0,
            media_type: processed.media_type.as_str().to_owned(),
            size: processed.data.len() as u64,
            width: processed.width,
            height: processed.height,
            sha256: processed.sha256.to_vec(),
            thumbnail: processed.thumbnail,
            created_at: self.messaging.now(),
            claimed_at: None,
            file: FileMeta::default(),
        };
        let meta = FileMeta {
            upload_sha256: Some(original),
            ..FileMeta::default()
        };
        let body = Bytes::from(processed.data);
        self.store_upload(
            admitted,
            Stored {
                attachment,
                meta,
                body,
                received,
            },
        )
        .await
    }

    /// Writes the bytes, then the row with the quotas and storage limits checked under the
    /// uploader's lock.
    pub(super) async fn store_upload(
        &self,
        admitted: &Admitted,
        stored: Stored,
    ) -> Result<UploadReply, Status> {
        let Stored {
            attachment,
            meta,
            body,
            received,
        } = stored;
        self.messaging
            .attachment_store()
            .reserve_blob(attachment.id)
            .await
            .map_err(domain_error)?;
        let body = Box::pin(stream::iter(chunks(body).map(Ok)));
        let blob = self
            .bytes
            .put(&attachment, body)
            .await
            .map_err(domain_error)?;
        let written = Written {
            attachment,
            blob,
            meta,
            received,
            session: None,
        };
        self.commit_upload(admitted, written).await
    }

    /// Adds the row of bytes that are written: the quotas and storage limits are checked
    /// under the uploader's lock.
    pub(super) async fn commit_upload(
        &self,
        admitted: &Admitted,
        written: Written,
    ) -> Result<UploadReply, Status> {
        self.try_commit(admitted, written)
            .await
            .map_err(domain_error)
    }

    /// [`Self::commit_upload`], with the error as the store gave it.
    pub(super) async fn try_commit(
        &self,
        admitted: &Admitted,
        written: Written,
    ) -> DomainResult<UploadReply> {
        let files = &self
            .settings()
            .map_err(|_| DomainError::NotAvailable("attachments"))?
            .files;
        let Written {
            attachment,
            blob,
            meta,
            received,
            session,
        } = written;
        // Every path stores through here, so every upload waits for a verdict the same way.
        let meta = match files.scan.scans(meta.kind) {
            true => FileMeta {
                scan_state: ScanState::Pending,
                ..meta
            },
            false => meta,
        };
        let reply = UploadReply {
            attachment_id: id_bytes(attachment.id.0),
            expires_at: micros(attachment.created_at + UPLOAD_TTL),
            media_type: attachment.media_type.clone(),
            size: attachment.size,
        };
        let now = attachment.created_at;
        let upload = FileUpload {
            attachment,
            blob,
            meta,
            storage: files.storage,
            max_file_bytes: files.max_bytes,
            session,
        };
        self.messaging
            .attachment_store()
            .put_file(upload, &admitted.quota, received, now)
            .await?;
        Ok(reply)
    }
}

/// What `start` uploads.
fn kind(start: &UploadStart) -> push_domain::AttachmentKind {
    match start.kind() {
        AttachmentKind::File => push_domain::AttachmentKind::File,
        _ => push_domain::AttachmentKind::Image,
    }
}

/// The upload quota of files: their count per hour as for images, their bytes against the
/// daily file bytes instead, which the store checks with the storage limits.
fn file_quota(settings: &AttachmentSettings) -> Quota {
    Quota {
        bytes_per_day: u64::MAX,
        ..settings.quota
    }
}

/// The body of an upload, at most `max_bytes`. It is reserved at its declared size when that
/// is known and within the limit, else grows by half, never past `max_bytes`: a doubling
/// buffer would peak near twice the limit.
pub(super) async fn collect(
    mut parts: impl Stream<Item = Result<UploadPart, Status>> + Unpin + Send,
    declared: Option<u64>,
    max_bytes: u64,
) -> Result<Vec<u8>, Status> {
    let known = declared.filter(|length| *length <= max_bytes);
    let first = known.unwrap_or_else(|| max_bytes.min(PREALLOCATE_AT_MOST as u64));
    let mut body = Vec::with_capacity(usize::try_from(first).unwrap_or(0));
    while let Some(part) = parts.next().await {
        match part?.part {
            Some(upload_part::Part::Chunk(chunk)) => {
                let needed = body.len() + chunk.len();
                if needed as u64 > max_bytes {
                    return Err(too_large());
                }
                if needed > body.capacity() {
                    let grown = (body.capacity() + body.capacity() / 2).max(needed);
                    let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);
                    body.reserve_exact(grown.min(limit) - body.len());
                }
                body.extend_from_slice(&chunk);
            }
            Some(upload_part::Part::Start(_)) => return Err(invalid("start comes once, first")),
            None => return Err(invalid("a part is empty")),
        }
    }
    Ok(body)
}

mod stream_upload;
pub(super) use stream_upload::ChunkPlan;
