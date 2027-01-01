//! How long an upload may take to arrive, and what it leaves for others meanwhile. The clock
//! of tokio is paused here, so the waits take no time.

use std::time::Duration;

use futures_util::{Stream, StreamExt, stream};
use push_proto::id_bytes;
use push_proto::internal::v1::{
    ChunkPart, ChunkStart, UploadPart, UploadSessionRef, UploadStart, chunk_part, upload_part,
};
use push_proto::v1::AttachmentKind;
use tonic::{Code, Status};

use super::super::file_upload::tests::{World, digest_of, files, refusal, world};
use push_domain::Clock;

const KIB: usize = 1024;

fn start(world: &World, kind: AttachmentKind, length: u64, digest: Vec<u8>) -> UploadStart {
    UploadStart {
        kind: kind.into(),
        file_name: "notes.txt".into(),
        content_sha256: digest,
        ..UploadStart::image(
            id_bytes(world.user.0),
            id_bytes(world.device.0),
            world.clock.now().timestamp(),
            "text/plain",
            Some(length),
        )
    }
}

fn part(part: upload_part::Part) -> Result<UploadPart, Status> {
    Ok(UploadPart { part: Some(part) })
}

/// `count` pieces of `size` bytes, one each `every`.
fn pieces(size: usize, count: usize, every: Duration) -> impl Stream<Item = Vec<u8>> + Send {
    stream::iter(0..count).then(move |_| async move {
        tokio::time::sleep(every).await;
        vec![b'a'; size]
    })
}

/// An upload of a text file that sends `body` and then nothing more, without an end.
async fn open_ended(
    world: &World,
    kind: AttachmentKind,
    body: impl Stream<Item = Vec<u8>> + Send + 'static,
) -> Status {
    let first = part(upload_part::Part::Start(start(
        world,
        kind,
        8 << 20,
        digest_of(b"x"),
    )));
    let body = body.map(|bytes| part(upload_part::Part::Chunk(bytes)));
    let parts = stream::once(async { first })
        .chain(body)
        .chain(stream::pending());
    let sent = world.attachments.upload_parts(Box::pin(parts));
    let ended = tokio::time::timeout(Duration::from_secs(3600), sent).await;
    ended
        .expect("the upload ends by itself")
        .expect_err("the body never ended")
}

fn assert_all_places_are_free(world: &World) {
    let api = &world.attachments;
    let settings = api.settings.as_ref().unwrap();
    assert!(api.uploads.is_empty());
    assert_eq!(
        (
            api.buffers.available_permits(),
            api.file_buffers.available_permits()
        ),
        (
            settings.max_concurrent_uploads,
            settings.files.max_concurrent_uploads
        )
    );
}

#[tokio::test(start_paused = true)]
async fn a_body_that_stops_ends_early_and_frees_its_place() {
    let world = world(files(&[]), None).await;
    for kind in [AttachmentKind::File, AttachmentKind::Image] {
        let began = tokio::time::Instant::now();
        let body = pieces(600 * KIB, 2, Duration::from_secs(1));

        let status = open_ended(&world, kind, body).await;

        assert_eq!(status.code(), Code::DeadlineExceeded, "{status:?}");
        assert!(began.elapsed() <= Duration::from_secs(32));
        assert_all_places_are_free(&world);
    }
}

#[tokio::test(start_paused = true)]
async fn a_body_that_trickles_ends_early_even_after_a_fast_start() {
    let world = world(files(&[]), None).await;
    let began = tokio::time::Instant::now();
    let fast = pieces(600 * KIB, 5, Duration::from_millis(10));
    let trickle = pieces(1, 3000, Duration::from_secs(1));

    let status = open_ended(&world, AttachmentKind::File, fast.chain(trickle)).await;

    assert_eq!(status.code(), Code::DeadlineExceeded, "{status:?}");
    assert!(began.elapsed() <= Duration::from_secs(31));
    assert_all_places_are_free(&world);
}

#[tokio::test(start_paused = true)]
async fn a_slow_phone_sends_the_largest_file() {
    let world = world(files(&[]), None).await;
    // 25 MiB at 12 KiB a second, with a break of 5 seconds after each 2 MiB.
    let size = 25 << 20;
    let digest = digest_of(&vec![b'a'; size]);
    let first = start(&world, AttachmentKind::File, size as u64, digest);
    let first = part(upload_part::Part::Start(first));
    let body = pieces(64 * KIB, size / (64 * KIB), Duration::from_millis(5333));
    let body = body.enumerate().then(|(index, bytes)| async move {
        if index % 32 == 31 {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        part(upload_part::Part::Chunk(bytes))
    });
    let parts = stream::once(async { first }).chain(body);

    let stored = world.attachments.upload_parts(Box::pin(parts)).await;

    assert_eq!(stored.unwrap().size, size as u64);
}

#[tokio::test(start_paused = true)]
async fn a_chunk_that_stops_ends_early_and_frees_its_place() {
    let world = world(files(&[]), None).await;
    let size = 8 << 20;
    let declared = UploadStart {
        declared_size: size,
        ..start(&world, AttachmentKind::File, size, digest_of(b"x"))
    };
    let opened = world.attachments.open_upload(declared).await.unwrap();
    let chunk = ChunkStart {
        session: Some(UploadSessionRef {
            user_id: id_bytes(world.user.0),
            device_id: id_bytes(world.device.0),
            issued_at: world.clock.now().timestamp(),
            session_id: opened.session_id,
        }),
        offset: 0,
        length: size,
        sha256: digest_of(b"x"),
    };
    let parts = stream::iter([
        chunk_part::Part::Start(chunk),
        chunk_part::Part::Chunk(vec![1; 10]),
    ]);
    let parts = parts.map(|part| Ok(ChunkPart { part: Some(part) }));
    let sent = world
        .attachments
        .put_chunk_parts(parts.chain(stream::pending()));

    let ended = tokio::time::timeout(Duration::from_secs(60), sent).await;

    let status = ended.expect("the chunk ends by itself").unwrap_err();
    assert_eq!(status.code(), Code::DeadlineExceeded, "{status:?}");
    assert_all_places_are_free(&world);
}

#[tokio::test(start_paused = true)]
async fn one_person_leaves_places_for_others() {
    let world = world(files(&[]), None).await;
    let other = world.stranger().await;
    let waits = || {
        let upload = open_ended(&world, AttachmentKind::File, stream::pending());
        Box::pin(tokio::time::timeout(Duration::from_millis(50), upload))
    };
    let (mut first, mut second) = (waits(), waits());
    let held = futures_util::future::join(&mut first, &mut second);
    let brief = Duration::from_millis(10);
    assert!(tokio::time::timeout(brief, held).await.is_err());

    let third = open_ended(&world, AttachmentKind::File, stream::empty()).await;
    assert_eq!(refusal(&third).0, Code::ResourceExhausted);
    let text = b"hello".to_vec();
    let first_part = start(&other, AttachmentKind::File, 5, digest_of(&text));
    let parts = [
        part(upload_part::Part::Start(first_part)),
        part(upload_part::Part::Chunk(text)),
    ];
    let stored = other.attachments.upload_parts(stream::iter(parts)).await;

    assert!(stored.is_ok(), "{stored:?}");
}

/// An agent of the person of `world`, with a device.
async fn agent_of(world: &World) -> World {
    let agent = world.stranger().await;
    let messaging = &world.attachments.messaging;
    messaging
        .enroll_agent(world.user, agent.user)
        .await
        .unwrap();
    agent
}

/// Starts an upload of `who` that waits for its bytes; `false` when it is refused.
async fn starts<'a>(
    who: &'a World,
    kind: AttachmentKind,
    held: &mut Vec<futures_util::future::BoxFuture<'a, Status>>,
) -> bool {
    let mut upload: futures_util::future::BoxFuture<'a, Status> =
        Box::pin(open_ended(who, kind, stream::pending()));
    let brief = Duration::from_millis(10);
    let waits = tokio::time::timeout(brief, &mut upload).await.is_err();
    held.extend(waits.then_some(upload));
    waits
}

#[tokio::test(start_paused = true)]
async fn a_person_with_agents_has_half_of_the_places_together() {
    let world = world(files(&[]), None).await;
    let other = world.stranger().await;
    let mut agents = Vec::new();
    for _ in 0..4 {
        agents.push(agent_of(&world).await);
    }
    for kind in [AttachmentKind::File, AttachmentKind::Image] {
        let mut held = Vec::new();
        // Two agents side by side each have their own two.
        for agent in [&agents[0], &agents[0], &agents[1], &agents[1]] {
            assert!(starts(agent, kind, &mut held).await);
        }
        assert!(!starts(&agents[2], kind, &mut held).await);
        assert!(!starts(&world, kind, &mut held).await, "the person too");
        assert!(starts(&other, kind, &mut held).await);
        held.pop();
        held.pop();
        assert!(starts(&agents[3], kind, &mut held).await, "one ended");
    }
    assert_all_places_are_free(&world);
}

#[tokio::test(start_paused = true)]
async fn the_first_byte_has_five_seconds_at_least() {
    let brief = [("PUSH_ATTACHMENT_UPLOAD_STALL_SECONDS", "6")];
    let world = world(files(&brief), None).await;
    let began = tokio::time::Instant::now();

    open_ended(&world, AttachmentKind::File, stream::pending()).await;

    assert_eq!(began.elapsed().as_secs(), 5);
}

#[tokio::test(start_paused = true)]
async fn a_body_that_does_not_begin_ends_sooner() {
    let world = world(files(&[]), None).await;
    let began = tokio::time::Instant::now();

    let status = open_ended(&world, AttachmentKind::File, stream::pending()).await;

    assert_eq!(status.code(), Code::DeadlineExceeded, "{status:?}");
    assert!(began.elapsed() <= Duration::from_secs(10));
}
