//! Streamed file uploads (docs/attachments.md): a file whose length is known goes from the
//! gateway's parts into the byte store as they arrive. Its SHA-256 and the head its type is
//! detected from are taken on the way, so nothing but the stream itself is held. A refusal
//! after the last byte deletes the object, so a refused file leaves nothing.
//!
//! A file without a declared length is buffered, up to [`BUFFERED_LIMIT`].

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::{Stream, StreamExt, stream};
use prost::bytes::Bytes;
use push_domain::attachments::BlobRecord;
use push_domain::{
    AttachmentId, ByteStream, Clock, DomainError, DomainResult, Notifier, Store, UploadSessionId,
};
use push_media::files::MAX_HEAD_BYTES;
use push_proto::internal::v1::{UploadPart, UploadReply, UploadStart, upload_part};
use sha2::{Digest, Sha256};
use tonic::Status;

use super::super::file_upload::{Checked, Refusal, check_content, check_digest};
use super::super::*;
use super::{Admitted, Written, collect};

/// The largest file buffered when its length is not declared.
const BUFFERED_LIMIT: u64 = 100 * 1024 * 1024;

/// What is taken from the body on its way to the store.
#[derive(Default)]
struct Tee {
    hasher: Sha256,
    head: Vec<u8>,
    received: u64,
    /// Whether the body ended: a write that fails before that failed on its own.
    ended: bool,
    failure: Option<Status>,
}

impl Tee {
    /// Takes the digest and the head of the next bytes of the body.
    fn absorb(&mut self, chunk: &[u8]) {
        self.hasher.update(chunk);
        self.received += chunk.len() as u64;
        let room = MAX_HEAD_BYTES.saturating_sub(self.head.len());
        self.head.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }

    /// Passes a part on as bytes, taking its digest and head; any other part ends the body.
    fn take(&mut self, part: Result<UploadPart, Status>) -> DomainResult<Bytes> {
        match part.map(|part| part.part) {
            Ok(Some(upload_part::Part::Chunk(chunk))) => {
                self.absorb(&chunk);
                Ok(Bytes::from(chunk))
            }
            Ok(_) => Err(self.fail(invalid("a part after start must be a chunk"))),
            Err(status) => Err(self.fail(status)),
        }
    }

    fn fail(&mut self, status: Status) -> DomainError {
        self.failure = Some(status);
        DomainError::Store("the upload body failed".into())
    }
}

fn locked(tee: &Mutex<Tee>) -> MutexGuard<'_, Tee> {
    tee.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `body`, marking `tee` as ended once it has ended.
fn finishing(
    body: impl Stream<Item = DomainResult<Bytes>> + Send + 'static,
    tee: &Arc<Mutex<Tee>>,
) -> ByteStream {
    let ended = Arc::clone(tee);
    let end =
        stream::once(async move { locked(&ended).ended = true }).filter_map(|()| async { None });
    Box::pin(body.chain(end))
}

/// The body of a file on its way into the store: its bytes, what is taken from them and the
/// upload session the file completes, if any.
pub(in crate::attachments) struct Source {
    body: ByteStream,
    tee: Arc<Mutex<Tee>>,
    session: Option<UploadSessionId>,
}

impl Source {
    /// The bytes of the chunk parts of an upload.
    pub(in crate::attachments) fn parts(
        parts: impl Stream<Item = Result<UploadPart, Status>> + Send + 'static,
    ) -> Self {
        let tee = Arc::new(Mutex::new(Tee::default()));
        let taken = Arc::clone(&tee);
        let body = finishing(parts.map(move |part| locked(&taken).take(part)), &tee);
        Self {
            body,
            tee,
            session: None,
        }
    }

    /// The bytes of the chunks of the session `session`, which the file completes.
    fn staged(bytes: ByteStream, session: UploadSessionId) -> Self {
        let tee = Arc::new(Mutex::new(Tee::default()));
        let taken = Arc::clone(&tee);
        let tapped = bytes.inspect(move |part| {
            if let Ok(chunk) = part {
                locked(&taken).absorb(chunk);
            }
        });
        Self {
            body: finishing(tapped, &tee),
            tee,
            session: Some(session),
        }
    }
}

impl<S, C, N> AttachmentsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// Stores a file, streamed when its length is declared and else buffered.
    pub(super) async fn upload_file(
        &self,
        start: &UploadStart,
        admitted: &Admitted,
        parts: impl Stream<Item = Result<UploadPart, Status>> + Unpin + Send + 'static,
    ) -> Result<UploadReply, Status> {
        let Some(size) = start.content_length else {
            let limit = admitted.max_bytes.min(BUFFERED_LIMIT);
            let body = collect(parts, None, limit).await?;
            return self.accept_file(start, admitted, body).await;
        };
        let required = self.settings()?.files.require_upload_digest;
        if required && start.content_sha256.is_empty() {
            return Err(Refusal::DigestRequired.into());
        }
        self.check_room(admitted.user, size).await?;
        self.stream_file(start, admitted, Source::parts(parts), size)
            .await
    }

    /// Writes the body of `size` bytes, then checks what was taken from it: the digest, the
    /// type and the room. The object is deleted when any of them refuses, and the upload
    /// session of the file, if any, closes with it.
    pub(in crate::attachments) async fn stream_file(
        &self,
        start: &UploadStart,
        admitted: &Admitted,
        source: Source,
        size: u64,
    ) -> Result<UploadReply, Status> {
        let Source { body, tee, session } = source;
        let id = AttachmentId(uuid::Uuid::new_v4());
        let store = self.messaging.attachment_store();
        store.reserve_blob(id).await.map_err(domain_error)?;
        let put = self.bytes.put_sized(id, size, body).await;
        let blob = put.map_err(|error| write_failed(&tee, size, error))?;
        let written = match self.row(start, admitted, &tee, (id, size), &blob) {
            Ok(written) => Written { session, ..written },
            Err(status) => {
                self.bytes.discard(&blob).await;
                if let Some(session) = session {
                    // A session that stays open is collected when it expires.
                    let _ = store.close_session(session).await;
                }
                return Err(status);
            }
        };
        match self.try_commit(admitted, written).await {
            Ok(reply) => Ok(reply),
            Err(error) => {
                // An unclear failure may have committed the row: its bytes stay.
                if certain(&error) {
                    self.bytes.discard(&blob).await;
                    if let Some(session) = session {
                        // The refusal rolled back the row and the session's close with it.
                        let _ = store.close_session(session).await;
                    }
                }
                Err(domain_error(error))
            }
        }
    }

    /// The row of the written bytes, when what was taken from them is accepted.
    fn row(
        &self,
        start: &UploadStart,
        admitted: &Admitted,
        tee: &Mutex<Tee>,
        (id, size): (AttachmentId, u64),
        blob: &BlobRecord,
    ) -> Result<Written, Status> {
        let settings = self.settings()?;
        let (sha256, head) = {
            let mut tee = locked(tee);
            (
                tee.hasher.clone().finalize().to_vec(),
                std::mem::take(&mut tee.head),
            )
        };
        check_digest(start, &sha256, size, settings.files.require_upload_digest)?;
        let detected = check_content(&settings.files, &settings.blocklist, start, &head, &sha256)?;
        let checked = Checked {
            detected,
            sha256,
            size,
            start,
        };
        let (attachment, meta) = checked.rows(id, admitted.user, self.messaging.now());
        Ok(Written {
            attachment,
            blob: blob.clone(),
            meta,
            received: size,
            session: None,
        })
    }
}

/// Whether `error` says the row was not added, so its bytes may go.
fn certain(error: &DomainError) -> bool {
    matches!(
        error,
        DomainError::RateLimited { .. }
            | DomainError::StorageExceeded { .. }
            | DomainError::Invalid(_)
            | DomainError::NotAllowed
            | DomainError::TargetNotFound
            | DomainError::AttachmentBlocked
    )
}

/// Why a write failed: the body's own failure, a body that is not its declared length, or
/// the store's, which is unavailable and may be tried again.
fn write_failed(tee: &Mutex<Tee>, size: u64, error: DomainError) -> Status {
    let mut tee = locked(tee);
    if let Some(status) = tee.failure.take() {
        return status;
    }
    let overran = tee.received > size;
    if overran || (tee.ended && tee.received < size) {
        return Refusal::DigestMismatch.into();
    }
    domain_error(error)
}

mod staged;
pub(in crate::attachments) use staged::ChunkPlan;

#[cfg(test)]
mod tests;
