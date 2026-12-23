//! Resumable uploads over the `UploadSessions` API on the in-memory store: what a session
//! takes, what it refuses, and what a refused or expired session leaves behind.

use chrono::TimeDelta;
use futures_util::stream;
use push_domain::{
    AttachmentFileStore, AttachmentId, AttachmentStore, Clock, DeviceId, UploadSessionId,
    UploadSessionStore, UserId,
};
use push_proto::internal::v1::{
    ChunkPart, ChunkReply, ChunkStart, UploadReply, UploadSessionRef, UploadSessionReply,
    UploadStart, chunk_part,
};
use push_proto::{error_from_status, id_bytes, remaining_bytes};
use tonic::{Code, Status};

use super::super::file_upload::tests::{PDF, World, digest_of, files, refusal, world};
use super::*;

/// The chunk size of these tests: the file of 36 bytes is three chunks.
const CHUNK: u64 = 16;

async fn small_chunks(settings: &[(&str, &str)]) -> World {
    let mut files = files(settings);
    files.sessions.chunk_bytes = CHUNK;
    world(files, None).await
}

fn reference(world: &World, session: &[u8]) -> UploadSessionRef {
    UploadSessionRef {
        user_id: id_bytes(world.user.0),
        device_id: id_bytes(world.device.0),
        issued_at: world.clock.now().timestamp(),
        session_id: session.to_vec(),
    }
}

fn parts(
    start: ChunkStart,
    body: &[u8],
) -> impl futures_util::Stream<Item = Result<ChunkPart, Status>> + Unpin + Send + 'static {
    let mut parts = vec![Ok(ChunkPart {
        part: Some(chunk_part::Part::Start(start)),
    })];
    parts.push(Ok(ChunkPart {
        part: Some(chunk_part::Part::Chunk(body.to_vec())),
    }));
    stream::iter(parts)
}

impl World {
    async fn open(&self, bytes: &[u8], digest: Vec<u8>) -> Result<UploadSessionReply, Status> {
        let start = UploadStart {
            file_name: "report.pdf".into(),
            content_sha256: digest,
            declared_size: bytes.len() as u64,
            ..UploadStart::image(
                id_bytes(self.user.0),
                id_bytes(self.device.0),
                self.clock.now().timestamp(),
                "application/pdf",
                None,
            )
        };
        self.attachments.open_upload(start).await
    }

    /// Opens a session for `bytes` under their own digest.
    async fn session(&self, bytes: &[u8]) -> Vec<u8> {
        self.open(bytes, digest_of(bytes)).await.unwrap().session_id
    }

    /// Sends `body` as the chunk at `offset`.
    async fn put(
        &self,
        session: &[u8],
        offset: u64,
        body: &[u8],
        sha256: Vec<u8>,
    ) -> Result<ChunkReply, Status> {
        let start = ChunkStart {
            session: Some(reference(self, session)),
            offset,
            length: body.len() as u64,
            sha256,
        };
        self.attachments.put_chunk_parts(parts(start, body)).await
    }

    /// Sends the chunk of `bytes` that starts at `offset`, with its digest.
    async fn put_chunk_of(
        &self,
        session: &[u8],
        bytes: &[u8],
        offset: u64,
    ) -> Result<ChunkReply, Status> {
        let end = bytes.len().min(offset as usize + CHUNK as usize);
        let chunk = &bytes[offset as usize..end];
        self.put(session, offset, chunk, digest_of(chunk)).await
    }

    async fn put_all(&self, session: &[u8], bytes: &[u8]) {
        let mut offset = self.status(session).await.unwrap().offset;
        while offset < bytes.len() as u64 {
            let sent = self.put_chunk_of(session, bytes, offset).await.unwrap();
            assert!(sent.stored);
            offset = sent.offset;
        }
    }

    async fn status(&self, session: &[u8]) -> Result<UploadSessionReply, Status> {
        let asked = reference(self, session);
        self.attachments.session_status(asked).await
    }

    async fn complete(&self, session: &[u8]) -> Result<UploadReply, Status> {
        let asked = reference(self, session);
        self.attachments.complete_upload(asked).await
    }

    /// The objects of the chunks the session holds.
    async fn staged(&self, session: &[u8]) -> Vec<AttachmentId> {
        let id = UploadSessionId(push_proto::id(session).unwrap());
        let (_, chunks) = self.store.upload_session(id).await.unwrap().unwrap();
        chunks.iter().map(|chunk| chunk.blob.object_id).collect()
    }

    async fn drain(&self) {
        let now = self.clock.now();
        self.attachments
            .bytes
            .drain(&self.store, now)
            .await
            .unwrap();
    }

    async fn has_object(&self, id: AttachmentId) -> bool {
        let found = push_domain::BlobStore::get(&self.store, id, None).await;
        found.unwrap().is_some()
    }

    /// Another user with a device, on the same service.
    async fn stranger(&self) -> World {
        let (user, device) = (UserId::new(), DeviceId::new());
        let messaging = &self.attachments.messaging;
        messaging.device_registered(device, user).await.unwrap();
        World {
            attachments: self.attachments.clone(),
            store: self.store.clone(),
            clock: self.clock.clone(),
            user,
            device,
        }
    }
}

#[tokio::test]
async fn a_file_is_taken_in_chunks_and_stored_whole() {
    let world = small_chunks(&[]).await;
    let opened = world.open(PDF, digest_of(PDF)).await.unwrap();
    assert_eq!((opened.offset, opened.chunk_size), (0, CHUNK));
    let session = opened.session_id;

    let first = world.put_chunk_of(&session, PDF, 0).await.unwrap();
    assert_eq!((first.stored, first.offset), (true, 16));
    assert_eq!(world.status(&session).await.unwrap().offset, 16);
    world.put_all(&session, PDF).await;
    assert_eq!(world.status(&session).await.unwrap().offset, 36);

    let reply = world.complete(&session).await.unwrap();
    let id = AttachmentId(push_proto::id(&reply.attachment_id).unwrap());
    assert_eq!(reply.media_type, "application/pdf");
    assert_eq!(reply.size, PDF.len() as u64);
    let stored = world.store.get(id).await.unwrap().unwrap();
    assert_eq!(stored.sha256, digest_of(PDF));
    assert_eq!(stored.file.file_name, "report.pdf");
    assert_eq!(world.stored_bytes(id).await.as_deref(), Some(PDF));
    assert_eq!(world.store.storage_used(world.user).await, Ok(36));
    let gone = world.status(&session).await.unwrap_err();
    assert_eq!(gone.code(), Code::NotFound);
}

#[tokio::test]
async fn a_chunk_with_the_wrong_digest_is_refused_and_the_offset_stays() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;
    world.put_chunk_of(&session, PDF, 0).await.unwrap();

    let wrong = world.put(&session, 16, &PDF[16..32], digest_of(b"x")).await;

    let status = wrong.unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(error_from_status(&status).message, "digest mismatch");
    assert_eq!(world.status(&session).await.unwrap().offset, 16);
    world.put_all(&session, PDF).await;
    assert!(world.complete(&session).await.is_ok());
}

#[tokio::test]
async fn a_chunk_out_of_order_stores_nothing_and_tells_the_offset() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;
    world.put_chunk_of(&session, PDF, 0).await.unwrap();

    let ahead = world.put_chunk_of(&session, PDF, 32).await.unwrap();
    let again = world.put_chunk_of(&session, PDF, 0).await.unwrap();

    assert_eq!((ahead.stored, ahead.offset), (false, 16));
    assert_eq!((again.stored, again.offset), (false, 16));
    assert_eq!(world.staged(&session).await.len(), 1);
}

#[tokio::test]
async fn a_chunk_of_the_wrong_size_is_refused() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;

    let short = world.put(&session, 0, &PDF[..10], Vec::new()).await;
    let long = world.put(&session, 0, &PDF[..20], Vec::new()).await;

    for refused in [short, long] {
        let status = refused.unwrap_err();
        let wrong = (
            Code::InvalidArgument,
            ErrorCode::Invalid,
            "wrong chunk length".to_owned(),
        );
        assert_eq!(refusal(&status), wrong);
    }
    assert_eq!(world.status(&session).await.unwrap().offset, 0);
}

#[tokio::test]
async fn a_dropped_chunk_is_sent_again_and_the_file_completes_whole() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;
    world.put_chunk_of(&session, PDF, 0).await.unwrap();
    let start = ChunkStart {
        session: Some(reference(&world, &session)),
        offset: 16,
        length: 16,
        sha256: digest_of(&PDF[16..32]),
    };
    let cut = vec![
        Ok(ChunkPart {
            part: Some(chunk_part::Part::Start(start)),
        }),
        Ok(ChunkPart {
            part: Some(chunk_part::Part::Chunk(PDF[16..24].to_vec())),
        }),
        Err(Status::cancelled("the connection dropped")),
    ];

    let dropped = world.attachments.put_chunk_parts(stream::iter(cut)).await;

    assert!(dropped.is_err());
    assert_eq!(world.status(&session).await.unwrap().offset, 16);
    world.put_chunk_of(&session, PDF, 16).await.unwrap();
    world.put_chunk_of(&session, PDF, 32).await.unwrap();
    let reply = world.complete(&session).await.unwrap();
    let id = AttachmentId(push_proto::id(&reply.attachment_id).unwrap());
    assert_eq!(world.stored_bytes(id).await.as_deref(), Some(PDF));
}

#[tokio::test]
async fn a_whole_file_digest_mismatch_stores_nothing_and_deletes_the_chunks() {
    let world = small_chunks(&[]).await;
    let session = world.open(PDF, digest_of(b"another file")).await;
    let session = session.unwrap().session_id;
    world.put_all(&session, PDF).await;
    let staged = world.staged(&session).await;
    assert_eq!(staged.len(), 3);

    let status = world.complete(&session).await.unwrap_err();

    assert_eq!(error_from_status(&status).message, "digest mismatch");
    world.assert_nothing_stored().await;
    let gone = world.status(&session).await.unwrap_err();
    assert_eq!(gone.code(), Code::NotFound);
    world.drain().await;
    for object in staged {
        assert!(!world.has_object(object).await, "a chunk object stays");
    }
}

#[tokio::test]
async fn a_file_the_policy_refuses_closes_the_session_at_completion() {
    let world = small_chunks(&[]).await;
    let mut executable = vec![0; 0x44];
    executable[..2].copy_from_slice(b"MZ");
    executable[0x3C] = 0x40;
    executable[0x40..].copy_from_slice(b"PE\0\0");
    let session = world.session(&executable).await;
    world.put_all(&session, &executable).await;

    let status = world.complete(&session).await.unwrap_err();

    assert_eq!(refusal(&status).2, "type not allowed");
    world.assert_nothing_stored().await;
    let gone = world.status(&session).await.unwrap_err();
    assert_eq!(gone.code(), Code::NotFound);
}

#[tokio::test]
async fn a_file_over_the_daily_bytes_closes_the_session_at_completion() {
    let limits = [
        ("PUSH_ATTACHMENT_MAX_FILE_BYTES", "40"),
        ("PUSH_ATTACHMENT_FILE_BYTES_PER_DAY", "40"),
    ];
    let world = small_chunks(&limits).await;
    let (first, second) = (world.session(PDF).await, world.session(PDF).await);
    world.put_all(&first, PDF).await;
    world.put_all(&second, PDF).await;
    world.complete(&first).await.unwrap();

    let status = world.complete(&second).await.unwrap_err();

    assert_eq!(status.code(), Code::ResourceExhausted);
    let gone = world.status(&second).await.unwrap_err();
    assert_eq!(gone.code(), Code::NotFound);
    assert_eq!(world.store.storage_used(world.user).await, Ok(36));
}

#[tokio::test]
async fn a_session_that_is_not_complete_is_not_completed() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;
    world.put_chunk_of(&session, PDF, 0).await.unwrap();

    let status = world.complete(&session).await.unwrap_err();

    assert_eq!(status.code(), Code::Aborted);
    assert_eq!(world.status(&session).await.unwrap().offset, 16);
}

#[tokio::test]
async fn an_expired_session_is_collected_with_its_chunk_objects() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;
    world.put_chunk_of(&session, PDF, 0).await.unwrap();
    let staged = world.staged(&session).await;
    world.clock.advance(TimeDelta::hours(25));

    let late = world.put_chunk_of(&session, PDF, 16).await.unwrap_err();
    assert_eq!(refusal(&late).2, "expired");
    let closed = expire_sessions(&world.attachments.messaging).await;
    assert_eq!(closed, Ok(1));
    world.drain().await;

    let gone = world.status(&session).await.unwrap_err();
    assert_eq!(gone.code(), Code::NotFound);
    assert_eq!(world.store.storage_used(world.user).await, Ok(0));
    for object in staged {
        assert!(!world.has_object(object).await);
    }
}

#[tokio::test]
async fn open_sessions_count_against_the_storage_quota_until_they_end() {
    let world = small_chunks(&[("PUSH_ATTACHMENT_STORAGE_PER_USER_BYTES", "50")]).await;
    let first = world.session(PDF).await;

    let full = world.open(PDF, digest_of(PDF)).await.unwrap_err();
    assert_eq!(full.code(), Code::ResourceExhausted);
    assert_eq!(remaining_bytes(&full), Some(14));
    let aborted = world
        .attachments
        .abort_upload(reference(&world, &first))
        .await;
    assert!(aborted.is_ok());

    assert_eq!(world.store.storage_used(world.user).await, Ok(0));
    assert!(world.open(PDF, digest_of(PDF)).await.is_ok());
}

#[tokio::test]
async fn a_user_holds_only_the_open_sessions_allowed() {
    let world = small_chunks(&[("PUSH_ATTACHMENT_UPLOAD_MAX_OPEN_SESSIONS", "1")]).await;
    world.session(PDF).await;

    let second = world.open(PDF, digest_of(PDF)).await.unwrap_err();

    assert_eq!(error_from_status(&second).code(), ErrorCode::RateLimited);
}

#[tokio::test]
async fn a_session_is_known_to_its_user_alone() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;
    let other = world.stranger().await;

    let put = other.put_chunk_of(&session, PDF, 0).await.unwrap_err();
    let status = other.status(&session).await.unwrap_err();
    let complete = other.complete(&session).await.unwrap_err();
    let abort = other.attachments.abort_upload(reference(&other, &session));
    let abort = abort.await.unwrap_err();

    for refused in [put, status, complete, abort] {
        assert_eq!(refused.code(), Code::NotFound);
    }
    assert!(world.status(&session).await.is_ok());
}

#[tokio::test]
async fn a_session_needs_a_size_and_a_digest() {
    let world = small_chunks(&[]).await;

    let nameless = world.open(PDF, Vec::new()).await.unwrap_err();
    assert_eq!(refusal(&nameless).2, "digest required");
    let empty = world.open(&[], digest_of(b"")).await.unwrap_err();
    assert_eq!(empty.code(), Code::OutOfRange);
    let big = world.open(&vec![0; 26 * 1024 * 1024], digest_of(b"")).await;
    assert_eq!(big.unwrap_err().code(), Code::OutOfRange);
}

#[tokio::test]
async fn a_lost_chunk_object_fails_the_completion_and_keeps_the_session() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;
    world.put_all(&session, PDF).await;
    let staged = world.staged(&session).await;
    push_domain::BlobStore::delete(&world.store, staged[1])
        .await
        .unwrap();

    let status = world.complete(&session).await.unwrap_err();

    assert_eq!(status.code(), Code::Unavailable);
    let usage = world.store.quota_usage(world.user, world.clock.now()).await;
    assert_eq!(usage.unwrap().uploads_last_hour, 0);
    assert_eq!(world.status(&session).await.unwrap().offset, 36);
}

#[tokio::test]
async fn a_chunk_request_has_one_start_and_then_bytes() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;
    let start = ChunkStart {
        session: Some(reference(&world, &session)),
        offset: 0,
        length: 16,
        sha256: Vec::new(),
    };
    let part = |part| Ok(ChunkPart { part: Some(part) });
    let twice = vec![
        part(chunk_part::Part::Start(start.clone())),
        part(chunk_part::Part::Start(start)),
    ];

    let status = world.attachments.put_chunk_parts(stream::iter(twice)).await;

    assert!(status.is_err());
    assert_eq!(world.status(&session).await.unwrap().offset, 0);
    let empty = world.attachments.put_chunk_parts(stream::empty()).await;
    assert_eq!(empty.unwrap_err().code(), Code::InvalidArgument);
}

#[tokio::test]
async fn a_chunk_needs_its_digest_unless_the_setting_is_off() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;

    let bare = world.put(&session, 0, &PDF[..16], Vec::new()).await;

    assert_eq!(refusal(&bare.unwrap_err()).2, "digest required");
    assert_eq!(world.status(&session).await.unwrap().offset, 0);
    let lax = small_chunks(&[("PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST", "false")]).await;
    let session = lax.session(PDF).await;
    let taken = lax.put(&session, 0, &PDF[..16], Vec::new()).await;
    assert!(taken.unwrap().stored);
}
