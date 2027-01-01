//! The bytes of uploads that are refused, break off or are given up count toward the limits of
//! their user, and the normal retry of a chunk does not count twice.

use chrono::TimeDelta;
use std::time::Duration;

use futures_util::{FutureExt, StreamExt, stream};
use push_domain::{AttachmentStore, Clock, InMemoryStore, Store};
use push_proto::id_bytes;
use push_proto::internal::v1::{
    ChunkPart, ChunkStart, UploadPart, UploadStart, chunk_part, upload_part,
};
use push_proto::v1::{AttachmentKind, ErrorCode};
use tokio::sync::mpsc;
use tonic::Status;

use super::super::file_upload::tests::{PDF, World, digest_of, files, refusal, world};
use super::super::resumable::tests::{reference, small_chunks};

/// A transaction that keeps every other use of the store waiting.
type Busy = <InMemoryStore as Store>::Tx;

/// One file of 40 bytes a day, and no larger one.
const FORTY_A_DAY: [(&str, &str); 2] = [
    ("PUSH_ATTACHMENT_MAX_FILE_BYTES", "40"),
    ("PUSH_ATTACHMENT_FILE_BYTES_PER_DAY", "40"),
];

fn start(world: &World, length: usize, digest: Vec<u8>) -> UploadPart {
    let start = UploadStart {
        kind: AttachmentKind::File.into(),
        file_name: "report.pdf".into(),
        content_sha256: digest,
        ..UploadStart::image(
            id_bytes(world.user.0),
            id_bytes(world.device.0),
            world.clock.now().timestamp(),
            "application/pdf",
            Some(length as u64),
        )
    };
    UploadPart {
        part: Some(upload_part::Part::Start(start)),
    }
}

fn chunk(bytes: &[u8]) -> UploadPart {
    UploadPart {
        part: Some(upload_part::Part::Chunk(bytes.to_vec())),
    }
}

/// Uploads `bytes` under `digest` in one request.
async fn upload(world: &World, bytes: &[u8], digest: Vec<u8>) -> Result<(), Status> {
    let parts = [Ok(start(world, bytes.len(), digest)), Ok(chunk(bytes))];
    let stored = world.attachments.upload_parts(stream::iter(parts)).await;
    stored.map(drop)
}

async fn uploads_this_hour(world: &World) -> u32 {
    let usage = world.store.quota_usage(world.user, world.clock.now()).await;
    usage.unwrap().uploads_last_hour
}

fn assert_rate_limited<T: std::fmt::Debug>(result: Result<T, Status>) {
    let status = result.expect_err("the limit is used up");
    assert_eq!(refusal(&status).1, ErrorCode::RateLimited, "{status:?}");
}

/// The start of the chunk of `PDF` at `offset` and its first `sent` bytes.
fn chunk_parts(
    world: &World,
    session: &[u8],
    offset: usize,
    sent: usize,
) -> [Result<ChunkPart, Status>; 2] {
    let whole = &PDF[offset..PDF.len().min(offset + 16)];
    let start = ChunkStart {
        session: Some(reference(world, session)),
        offset: offset as u64,
        length: whole.len() as u64,
        sha256: digest_of(whole),
    };
    let parts = [
        chunk_part::Part::Start(start),
        chunk_part::Part::Chunk(whole[..sent].to_vec()),
    ];
    parts.map(|part| Ok(ChunkPart { part: Some(part) }))
}

/// The chunk of `PDF` at `offset`, of which only `sent` bytes arrive before it breaks off.
async fn broken_chunk(world: &World, session: &[u8], offset: usize, sent: usize) {
    let parts = chunk_parts(world, session, offset, sent);
    let gone = stream::once(async { Err(Status::cancelled("the connection dropped")) });
    let broken = world
        .attachments
        .put_chunk_parts(Box::pin(stream::iter(parts).chain(gone)))
        .await;
    assert!(broken.is_err());
}

#[tokio::test]
async fn the_bytes_of_a_session_that_was_given_up_count_toward_the_day() {
    let world = small_chunks(&FORTY_A_DAY).await;
    let session = world.session(PDF).await;
    world.put_chunk_of(&session, PDF, 0).await.unwrap();
    let aborted = reference(&world, &session);
    world.attachments.abort_upload(aborted).await.unwrap();

    assert_rate_limited(world.open(PDF, digest_of(PDF)).await);
    assert_rate_limited(upload(&world, PDF, digest_of(PDF)).await);
    world.clock.advance(TimeDelta::hours(25));
    world.open(PDF, digest_of(PDF)).await.unwrap();
}

#[tokio::test]
async fn the_sessions_a_user_opens_in_an_hour_count_as_uploads() {
    let world = small_chunks(&[]).await;
    for _ in 0..60 {
        let session = world.session(PDF).await;
        let opened = reference(&world, &session);
        world.attachments.abort_upload(opened).await.unwrap();
    }

    assert_rate_limited(world.open(PDF, digest_of(PDF)).await);
    world.clock.advance(TimeDelta::minutes(61));
    world.open(PDF, digest_of(PDF)).await.unwrap();
}

#[tokio::test]
async fn a_completed_session_is_one_upload_and_the_last_of_the_hour_completes() {
    let world = small_chunks(&[]).await;
    for _ in 0..59 {
        upload(&world, PDF, digest_of(PDF)).await.unwrap();
    }
    let session = world.session(PDF).await;
    world.put_all(&session, PDF).await;
    world.complete(&session).await.unwrap();

    assert_eq!(uploads_this_hour(&world).await, 60);
}

#[tokio::test]
async fn a_chunk_over_the_bytes_of_the_day_is_refused_before_it_is_read() {
    let world = small_chunks(&FORTY_A_DAY).await;
    let (first, second) = (world.session(PDF).await, world.session(PDF).await);
    world.put_all(&first, PDF).await;

    assert_rate_limited(world.put_chunk_of(&second, PDF, 0).await);
    // The file whose bytes all came still completes.
    world.complete(&first).await.unwrap();
}

#[tokio::test]
async fn a_refused_upload_counts_as_an_upload_with_its_bytes() {
    let world = world(files(&FORTY_A_DAY), None).await;

    let wrong = upload(&world, PDF, digest_of(b"other")).await;

    assert_eq!(refusal(&wrong.unwrap_err()).2, "digest mismatch");
    assert_eq!(uploads_this_hour(&world).await, 1);
    assert_rate_limited(upload(&world, PDF, digest_of(PDF)).await);
}

#[tokio::test]
async fn an_upload_without_a_body_counts_nothing() {
    let world = world(files(&[]), None).await;
    let parts = [Ok(start(&world, PDF.len(), Vec::new())), Ok(chunk(PDF))];

    let refused = world.attachments.upload_parts(stream::iter(parts)).await;

    assert_eq!(refusal(&refused.unwrap_err()).2, "digest required");
    assert_eq!(uploads_this_hour(&world).await, 0);
}

#[tokio::test]
async fn an_upload_whose_connection_ends_counts_what_arrived() {
    let world = world(files(&[]), None).await;
    let parts = [
        Ok(start(&world, PDF.len(), digest_of(PDF))),
        Ok(chunk(&PDF[..20])),
    ];
    let waiting = stream::iter(parts).chain(stream::pending());
    let mut sent = Box::pin(world.attachments.upload_parts(waiting));
    let brief = std::time::Duration::from_millis(50);
    assert!(tokio::time::timeout(brief, &mut sent).await.is_err());

    // The gateway drops its call when the client goes.
    drop(sent);

    for _ in 0..100 {
        if uploads_this_hour(&world).await == 1 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the bytes were not counted");
}

#[tokio::test]
async fn a_retry_of_a_broken_chunk_does_not_count_twice() {
    let world = small_chunks(&FORTY_A_DAY).await;
    let session = world.session(PDF).await;
    world.put_chunk_of(&session, PDF, 0).await.unwrap();
    for _ in 0..3 {
        broken_chunk(&world, &session, 16, 15).await;
    }

    world.put_all(&session, PDF).await;
    world.complete(&session).await.unwrap();

    // 36 of 40 bytes are used: what broke off counts no more.
    upload(&world, b"text", digest_of(b"text")).await.unwrap();
    assert_rate_limited(upload(&world, b"t", digest_of(b"t")).await);
}

#[tokio::test]
async fn endless_tries_of_a_chunk_count() {
    let world = small_chunks(&FORTY_A_DAY).await;
    let session = world.session(PDF).await;
    for _ in 0..8 {
        broken_chunk(&world, &session, 0, 15).await;
    }

    assert_rate_limited(world.put_chunk_of(&session, PDF, 0).await);
    assert_rate_limited(upload(&world, PDF, digest_of(PDF)).await);
}

async fn file_bytes(world: &World) -> u64 {
    let usage = world.store.quota_usage(world.user, world.clock.now()).await;
    usage.unwrap().file_bytes_last_day
}

/// Waits until `bytes` of files count.
async fn counted(world: &World, bytes: u64) {
    for _ in 0..100 {
        if file_bytes(world).await == bytes {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{} bytes count, not {bytes}", file_bytes(world).await);
}

/// The end of a body whose sender is gone. The store is busy from then on, until the
/// transaction that `busy` gets is dropped.
fn gone_while_busy<T: Send + 'static>(
    world: &World,
    busy: mpsc::Sender<Busy>,
) -> impl futures_util::Stream<Item = Result<T, Status>> + Send + 'static {
    let store = world.store.clone();
    stream::once(async move {
        let held = store.begin().await.unwrap();
        busy.send(held).await.unwrap();
        Err(Status::cancelled("the connection ended"))
    })
}

/// Drops `sent` while it waits for the store, as the server does when a client is gone.
async fn dropped_while_busy(sent: impl Future<Output = ()>, mut busy: mpsc::Receiver<Busy>) {
    let mut sent = Box::pin(sent);
    let brief = Duration::from_millis(50);
    assert!(tokio::time::timeout(brief, &mut sent).await.is_err());
    drop(sent);
    drop(busy.recv().await.expect("the body ended"));
}

#[tokio::test]
async fn a_file_dropped_while_it_is_counted_still_counts() {
    let world = world(files(&[]), None).await;
    let (busy, held) = mpsc::channel(1);
    let parts = [
        Ok(start(&world, PDF.len(), digest_of(PDF))),
        Ok(chunk(&PDF[..20])),
    ];
    let parts = stream::iter(parts).chain(gone_while_busy(&world, busy));
    let sent = world.attachments.upload_parts(Box::pin(parts)).map(drop);

    dropped_while_busy(sent, held).await;

    counted(&world, 20).await;
}

#[tokio::test]
async fn a_chunk_dropped_while_it_is_counted_still_counts() {
    let world = small_chunks(&[]).await;
    let session = world.session(PDF).await;
    let (busy, held) = mpsc::channel(1);
    let parts = stream::iter(chunk_parts(&world, &session, 0, 10));
    let parts = parts.chain(gone_while_busy(&world, busy));
    let sent = world.attachments.put_chunk_parts(Box::pin(parts)).map(drop);

    dropped_while_busy(sent, held).await;

    counted(&world, 10).await;
}

#[tokio::test]
async fn a_chunk_whose_session_is_deleted_meanwhile_counts() {
    for is_whole in [true, false] {
        let world = small_chunks(&[]).await;
        let session = world.session(PDF).await;
        let (api, deleted) = (world.attachments.clone(), reference(&world, &session));
        let rest = stream::once(async move {
            api.abort_upload(deleted).await.unwrap();
            if !is_whole {
                return Err(Status::cancelled("the connection ended"));
            }
            let rest = chunk_part::Part::Chunk(PDF[10..16].to_vec());
            Ok(ChunkPart { part: Some(rest) })
        });
        let parts = stream::iter(chunk_parts(&world, &session, 0, 10)).chain(rest);

        let sent = world.attachments.put_chunk_parts(Box::pin(parts)).await;

        assert!(sent.is_err());
        assert_eq!(file_bytes(&world).await, if is_whole { 16 } else { 10 });
    }
}

#[tokio::test]
async fn a_body_that_fails_is_no_failure_of_the_service() {
    let world = world(files(&[]), None).await;
    for lost in [Status::unknown("h2"), Status::internal("h2")] {
        let parts = [
            Ok(start(&world, PDF.len(), digest_of(PDF))),
            Ok(chunk(&PDF[..20])),
            Err(lost),
        ];
        let sent = world.attachments.upload_parts(stream::iter(parts)).await;
        assert!(sent.is_err());
    }
    assert_eq!(file_bytes(&world).await, 40);
}
