//! Resumable file uploads (docs/attachments.md): the `UploadSessions` gRPC service the
//! gateway's `/v1/attachments/uploads` routes call. A session declares a file, takes it in
//! chunks in order, each staged as an object of its own, and completes it into an attachment
//! through the checks of a streamed upload. A session belongs to the user who opened it: any
//! other user is told it does not exist.

use std::sync::Arc;

use futures_util::{Stream, StreamExt};
use push_domain::{
    ChunkRefusal, Clock, Notifier, SessionLimits, Store, UploadChunk, UploadSession,
    UploadSessionId, UserId,
};
use push_proto::internal::v1::attachments_server::AttachmentsServer;
use push_proto::internal::v1::upload_sessions_server::UploadSessionsServer;
use push_proto::internal::v1::{
    AbortReply, ChunkPart, ChunkReply, ChunkStart, UploadReply, UploadSessionRef,
    UploadSessionReply, UploadStart, chunk_part, upload_sessions_server,
};
use push_proto::v1::{AttachmentKind, ErrorCode};
use tonic::service::{Interceptor, Routes};
use tonic::{Code, Request, Response, Status, Streaming};

use super::file_upload::Refusal;
use super::pace::Pace;
use super::receipt::{Arriving, Receipt};
use super::upload::ChunkPlan;
use super::*;

/// The `UploadSessions` service. It shares the state of the [`AttachmentsApi`] it was made
/// from: the upload slots, the buffers and the byte store.
pub struct UploadSessionsApi<S, C, N>(AttachmentsApi<S, C, N>);

/// The `Attachments` and `UploadSessions` services of `api`, both behind `guard`.
pub fn attachment_routes<S, C, N>(
    api: AttachmentsApi<S, C, N>,
    guard: impl Interceptor + Clone + Send + Sync + 'static,
) -> Routes
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    let sessions = UploadSessionsServer::with_interceptor(api.upload_sessions(), guard.clone());
    Routes::new(AttachmentsServer::with_interceptor(api, guard)).add_service(sessions)
}

impl<S, C, N> Clone for AttachmentsApi<S, C, N> {
    fn clone(&self) -> Self {
        Self {
            messaging: Arc::clone(&self.messaging),
            settings: self.settings.clone(),
            uploads: self.uploads.clone(),
            buffers: Arc::clone(&self.buffers),
            file_buffers: Arc::clone(&self.file_buffers),
            decodes: self.decodes.clone(),
            bytes: self.bytes.clone(),
        }
    }
}

fn no_session() -> Status {
    refused(Code::NotFound, ErrorCode::TargetNotFound, "no such session")
}

fn expired() -> Status {
    refused(Code::NotFound, ErrorCode::TargetNotFound, "expired")
}

fn incomplete() -> Status {
    refused(Code::Aborted, ErrorCode::Invalid, "incomplete")
}

fn wrong_length() -> Status {
    refused(
        Code::InvalidArgument,
        ErrorCode::Invalid,
        "wrong chunk length",
    )
}

/// Who asks about a session, as the start of an upload of a file.
fn caller(reference: &UploadSessionRef) -> UploadStart {
    UploadStart {
        user_id: reference.user_id.clone(),
        device_id: reference.device_id.clone(),
        issued_at: reference.issued_at,
        kind: AttachmentKind::File.into(),
        ..UploadStart::default()
    }
}

/// What a chunk request does to a session.
enum Plan {
    Take(ChunkPlan),
    /// The chunk is not the next one; the session is at this offset.
    Behind(u64),
}

impl<S, C, N> AttachmentsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// The `UploadSessions` service beside this `Attachments` service.
    pub fn upload_sessions(&self) -> UploadSessionsApi<S, C, N> {
        UploadSessionsApi(self.clone())
    }

    /// The session `id` of `user` with its chunks; every other case is "no such session".
    async fn owned(
        &self,
        user: UserId,
        id: &[u8],
    ) -> Result<(UploadSession, Vec<UploadChunk>), Status> {
        let id = parse_id(id, "session_id", UploadSessionId)?;
        let found = (self.messaging.attachment_store())
            .upload_session(id)
            .await
            .map_err(domain_error)?;
        found
            .filter(|(session, _)| session.user == user)
            .ok_or_else(no_session)
    }

    /// [`Self::owned`], and not expired.
    async fn live(
        &self,
        user: UserId,
        id: &[u8],
    ) -> Result<(UploadSession, Vec<UploadChunk>), Status> {
        let (session, chunks) = self.owned(user, id).await?;
        if session.expired(self.messaging.now()) {
            return Err(expired());
        }
        Ok((session, chunks))
    }

    /// Opens a session for the whole file `start` declares: its size, its SHA-256, its name.
    pub(crate) async fn open_upload(
        &self,
        start: UploadStart,
    ) -> Result<UploadSessionReply, Status> {
        let settings = self.settings()?;
        let files = &settings.files;
        let start = UploadStart {
            kind: AttachmentKind::File.into(),
            ..start
        };
        let user = self.identify_caller(&start).await?;
        if start.declared_size == 0 || start.declared_size > files.max_bytes {
            return Err(too_large());
        }
        if start.content_sha256.len() != 32 {
            return Err(Refusal::DigestRequired.into());
        }
        if settings.blocklist.contains(&start.content_sha256) {
            return Err(Refusal::Blocked.into());
        }
        let now = self.messaging.now();
        let session = UploadSession {
            // Random and unguessable: the id is the only name of the session.
            id: UploadSessionId(uuid::Uuid::new_v4()),
            user,
            declared_size: start.declared_size,
            sha256: start.content_sha256,
            chunk_size: files.sessions.chunk_bytes,
            file_name: start.file_name,
            declared_type: start.declared_type,
            expires_at: now + chrono::Duration::from_std(files.sessions.ttl).unwrap_or_default(),
        };
        let limits = SessionLimits {
            max_open: files.sessions.max_open,
            uploads_per_hour: settings.quota.uploads_per_hour,
            storage: files.storage,
            max_file_bytes: files.max_bytes,
        };
        let opened = session.clone();
        let store = self.messaging.attachment_store();
        store
            .open_session(session, limits, now)
            .await
            .map_err(domain_error)?;
        Ok(reply(&opened, 0))
    }

    /// Where a session is.
    pub(crate) async fn session_status(
        &self,
        reference: UploadSessionRef,
    ) -> Result<UploadSessionReply, Status> {
        let user = self.identify_caller(&caller(&reference)).await?;
        let (session, chunks) = self.live(user, &reference.session_id).await?;
        Ok(reply(&session, chunks.len()))
    }

    /// Takes the next chunk of a session: `start`, then its bytes. A chunk that is not the next
    /// one is told where the session is and stores nothing.
    pub(crate) async fn put_chunk_parts(
        &self,
        mut parts: impl Stream<Item = Result<ChunkPart, Status>> + Unpin + Send + 'static,
    ) -> Result<ChunkReply, Status> {
        let first = parts.next().await.transpose()?.and_then(|part| part.part);
        let Some(chunk_part::Part::Start(start)) = first else {
            return Err(invalid("the first part must be start"));
        };
        let reference = start.session.clone().unwrap_or_default();
        let admitted = self.hold(&caller(&reference)).await?;
        let (session, chunks) = self.live(admitted.user, &reference.session_id).await?;
        let plan = match self.plan(&session, chunks.len(), &start)? {
            Plan::Take(plan) => plan,
            Plan::Behind(offset) => {
                return Ok(ChunkReply {
                    stored: false,
                    offset,
                });
            }
        };
        self.check_chunk_room(&session, plan.length).await?;
        let receipt = Receipt::new(&self.messaging, Arriving::Chunk(session.user, session.id));
        let pace = Pace::from(self.settings()?.files.receiving);
        let parts = pace.keep(parts, receipt.received());
        let stored = self.store_chunk(&session, plan, parts).await;
        receipt.settle(&stored, Option::is_some).await;
        match stored? {
            Some(offset) => Ok(ChunkReply {
                stored: true,
                offset,
            }),
            None => self.behind(admitted.user, &reference).await,
        }
    }

    /// Refuses a chunk of `length` bytes that is over the file bytes of the day. Its own earlier
    /// tries do not stand in its way.
    async fn check_chunk_room(&self, session: &UploadSession, length: u64) -> Result<(), Status> {
        let (store, now) = (self.messaging.attachment_store(), self.messaging.now());
        let usage = store.quota_usage(session.user, now).await;
        let received = usage.map_err(domain_error)?.file_bytes_last_day;
        let tried = store.tried_bytes(session.id, now).await;
        let retries = self.settings()?.files.sessions.chunk_retries;
        let forgiven = retries.forgiven(tried.map_err(domain_error)?, length);
        self.check_file_day(received.saturating_sub(forgiven), length)
    }

    fn plan(
        &self,
        session: &UploadSession,
        stored: usize,
        start: &ChunkStart,
    ) -> Result<Plan, Status> {
        let stored = u32::try_from(stored).unwrap_or(u32::MAX);
        let now = self.messaging.now();
        match session.next_index(stored, start.offset, start.length, now) {
            Ok(index) => Ok(Plan::Take(ChunkPlan {
                index,
                length: start.length,
                sha256: start.sha256.clone(),
            })),
            Err(ChunkRefusal::OutOfOrder { current }) => Ok(Plan::Behind(current)),
            Err(ChunkRefusal::WrongLength { .. }) => Err(wrong_length()),
            Err(ChunkRefusal::Expired) => Err(expired()),
        }
    }

    /// The answer to a chunk that another request took the place of.
    async fn behind(
        &self,
        user: UserId,
        reference: &UploadSessionRef,
    ) -> Result<ChunkReply, Status> {
        let (session, chunks) = self.owned(user, &reference.session_id).await?;
        Ok(ChunkReply {
            stored: false,
            offset: session.offset(u32::try_from(chunks.len()).unwrap_or(u32::MAX)),
        })
    }

    /// Stores the file of a session whose every byte is there.
    pub(crate) async fn complete_upload(
        &self,
        reference: UploadSessionRef,
    ) -> Result<UploadReply, Status> {
        let admitted = self.hold(&caller(&reference)).await?;
        let (session, chunks) = self.live(admitted.user, &reference.session_id).await?;
        if !session.complete(u32::try_from(chunks.len()).unwrap_or(u32::MAX)) {
            return Err(incomplete());
        }
        self.complete_staged(&session, chunks, &admitted).await
    }

    /// Deletes a session, even an expired one.
    pub(crate) async fn abort_upload(&self, reference: UploadSessionRef) -> Result<(), Status> {
        let user = self.identify_caller(&caller(&reference)).await?;
        let (session, _) = self.owned(user, &reference.session_id).await?;
        let store = self.messaging.attachment_store();
        store
            .close_session(session.id)
            .await
            .map_err(domain_error)?;
        Ok(())
    }
}

/// The reply about `session` with `stored` chunks.
fn reply(session: &UploadSession, stored: usize) -> UploadSessionReply {
    let stored = u32::try_from(stored).unwrap_or(u32::MAX);
    UploadSessionReply {
        session_id: id_bytes(session.id.0),
        offset: session.offset(stored),
        declared_size: session.declared_size,
        chunk_size: session.chunk_size,
        expires_at: micros(session.expires_at),
    }
}

/// Closes the sessions that expired; their chunk objects are deleted with the others.
pub(crate) async fn expire_sessions<S, C, N>(messaging: &Messaging<S, C, N>) -> DomainResult<u64>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    let closed = (messaging.attachment_store())
        .expire_sessions(messaging.now())
        .await?;
    if closed > 0 {
        tracing::info!(sessions = closed, "expired upload sessions closed");
    }
    Ok(closed)
}

#[tonic::async_trait]
impl<S, C, N> upload_sessions_server::UploadSessions for UploadSessionsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    async fn create(
        &self,
        request: Request<UploadStart>,
    ) -> Result<Response<UploadSessionReply>, Status> {
        self.0
            .open_upload(request.into_inner())
            .await
            .map(Response::new)
    }

    async fn status(
        &self,
        request: Request<UploadSessionRef>,
    ) -> Result<Response<UploadSessionReply>, Status> {
        self.0
            .session_status(request.into_inner())
            .await
            .map(Response::new)
    }

    async fn put_chunk(
        &self,
        request: Request<Streaming<ChunkPart>>,
    ) -> Result<Response<ChunkReply>, Status> {
        self.0
            .put_chunk_parts(request.into_inner())
            .await
            .map(Response::new)
    }

    async fn complete(
        &self,
        request: Request<UploadSessionRef>,
    ) -> Result<Response<UploadReply>, Status> {
        self.0
            .complete_upload(request.into_inner())
            .await
            .map(Response::new)
    }

    async fn abort(
        &self,
        request: Request<UploadSessionRef>,
    ) -> Result<Response<AbortReply>, Status> {
        self.0.abort_upload(request.into_inner()).await?;
        Ok(Response::new(AbortReply {}))
    }
}

#[cfg(test)]
pub(super) mod tests;
