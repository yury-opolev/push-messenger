//! The bytes of resumable uploads: a chunk goes from its request into a staged object, and a
//! completed session's chunks go in order through the same checks as a streamed file into the
//! final object.

use futures_util::{Stream, StreamExt, stream};
use push_domain::attachments::BlobRecord;
use push_domain::{
    AttachmentId, ByteStream, Clock, DomainError, Notifier, Store, UploadChunk, UploadSession,
};
use push_proto::internal::v1::{ChunkPart, UploadPart, UploadReply, UploadStart, chunk_part};
use push_proto::v1::AttachmentKind;
use sha2::Digest;
use tonic::Status;

use super::super::super::file_upload::Refusal;
use super::super::super::*;
use super::super::Admitted;
use super::{Source, locked, write_failed};

/// What a chunk request says about its chunk, checked against the session.
pub(in crate::attachments) struct ChunkPlan {
    /// The index the chunk takes.
    pub(in crate::attachments) index: u32,
    pub(in crate::attachments) length: u64,
    /// The digest the client declared, or empty.
    pub(in crate::attachments) sha256: Vec<u8>,
}

/// The parts of a chunk request as the parts of an upload.
fn as_upload_parts(
    parts: impl Stream<Item = Result<ChunkPart, Status>> + Send + 'static,
) -> impl Stream<Item = Result<UploadPart, Status>> + Send + 'static {
    parts.map(|part| match part?.part {
        Some(chunk_part::Part::Chunk(chunk)) => Ok(UploadPart {
            part: Some(push_proto::internal::v1::upload_part::Part::Chunk(chunk)),
        }),
        _ => Err(invalid("a part after start must be a chunk")),
    })
}

/// The staged chunks as one body, read one object after another.
fn staged_body(bytes: crate::AttachmentBytes, chunks: Vec<UploadChunk>) -> ByteStream {
    let bodies = stream::iter(chunks).then(move |chunk| {
        let bytes = bytes.clone();
        async move { read_chunk(&bytes, &chunk.blob).await }
    });
    Box::pin(bodies.flat_map(|body| body))
}

async fn read_chunk(bytes: &crate::AttachmentBytes, blob: &BlobRecord) -> ByteStream {
    let id = blob.object_id;
    match bytes.read(id, blob).await {
        Ok(Some(read)) => read.body,
        Ok(None) => failed("a staged chunk is missing"),
        Err(error) => Box::pin(stream::once(async move { Err(error) })),
    }
}

fn failed(message: &'static str) -> ByteStream {
    Box::pin(stream::once(async move {
        Err(DomainError::Store(message.into()))
    }))
}

impl<S, C, N> AttachmentsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// Stages the bytes of one chunk of `session` and adds it. A chunk that another request
    /// took the place of is not added, and its object goes. `None` means that.
    pub(in crate::attachments) async fn store_chunk(
        &self,
        session: &UploadSession,
        plan: ChunkPlan,
        parts: impl Stream<Item = Result<ChunkPart, Status>> + Send + 'static,
    ) -> Result<Option<u64>, Status> {
        let ChunkPlan {
            index,
            length,
            sha256,
        } = plan;
        if sha256.is_empty() && self.settings()?.files.require_upload_digest {
            return Err(Refusal::DigestRequired.into());
        }
        let store = self.messaging.attachment_store();
        let id = AttachmentId(uuid::Uuid::new_v4());
        store.reserve_blob(id).await.map_err(domain_error)?;
        let Source { body, tee, .. } = Source::parts(as_upload_parts(parts));
        let put = self.bytes.put_sized(id, length, body).await;
        let blob = put.map_err(|error| write_failed(&tee, length, error))?;
        let digest = locked(&tee).hasher.clone().finalize().to_vec();
        if !sha256.is_empty() && sha256 != digest {
            self.bytes.discard(&blob).await;
            return Err(Refusal::DigestMismatch.into());
        }
        let chunk = UploadChunk {
            index,
            size: length,
            sha256: digest,
            blob: blob.clone(),
        };
        // An unclear failure may have added the chunk: its object stays.
        let retries = self.settings()?.files.sessions.chunk_retries;
        let now = self.messaging.now();
        let added = store.add_chunk(session.id, chunk, retries, now).await;
        if added == Ok(false) {
            self.bytes.discard(&blob).await;
        }
        Ok(added
            .map_err(domain_error)?
            .then(|| session.offset(index + 1)))
    }

    /// Stores the file of `session` from its `chunks`, which together are all of it.
    pub(in crate::attachments) async fn complete_staged(
        &self,
        session: &UploadSession,
        chunks: Vec<UploadChunk>,
        admitted: &Admitted,
    ) -> Result<UploadReply, Status> {
        let start = UploadStart {
            kind: AttachmentKind::File.into(),
            file_name: session.file_name.clone(),
            declared_type: session.declared_type.clone(),
            content_sha256: session.sha256.clone(),
            declared_size: session.declared_size,
            ..UploadStart::default()
        };
        let body = staged_body(self.bytes.clone(), chunks);
        let source = Source::staged(body, session.id);
        self.stream_file(&start, admitted, source, session.declared_size)
            .await
    }
}
