//! Scans end to end on the in-memory store: a file waits for its verdict, the verdict moves
//! its downloads and its message, and a scanner that fails quarantines it.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use chrono::TimeDelta;
use futures_util::TryStreamExt;
use push_audit::record::{Body, Payload, RecordKind};
use push_credentials::ReloadableSecret;
use push_domain::{
    AttachmentFileStore, AttachmentId, BlobStore, ByteStream, Clock, Event, ScanState,
};
use push_proto::internal::v1::{DownloadRequest, UploadPart, UploadStart, upload_part};
use push_proto::v1::ErrorCode;
use push_proto::{error_from_status, id_bytes};
use tonic::{Code, Status};

use super::{ScanWorker, Scanner, Verdict};
use crate::attachment_bytes::AttachmentBytes;
use crate::attachment_settings::AttachmentSettings;
use crate::attachments::LinkKeys;
use crate::attachments::download::tests::{World, world_with};
use crate::files_config::FilesConfig;

const KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
const PDF: &[u8] = b"%PDF-1.7\n1 0 obj << >> endobj\n%%EOF\n";
const HOOK: [(&str, &str); 3] = [
    ("PUSH_ATTACHMENT_SCAN_MODE", "hook"),
    ("PUSH_ATTACHMENT_SCAN_URL", "https://scanner.invalid/scan"),
    ("PUSH_ATTACHMENT_SCAN_RETRIES", "2"),
];

/// A scanner that answers from a list, then with errors, and keeps what it was given.
struct Fake {
    answers: Mutex<VecDeque<Verdict>>,
    calls: AtomicUsize,
    seen: Mutex<Vec<Vec<u8>>>,
}

impl Fake {
    fn answering(answers: &[Verdict]) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.iter().copied().collect()),
            calls: AtomicUsize::new(0),
            seen: Mutex::default(),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Scanner for Fake {
    async fn scan(&self, _id: AttachmentId, body: ByteStream) -> Verdict {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let Ok(parts) = body.try_collect::<Vec<_>>().await else {
            return Verdict::Error;
        };
        self.seen.lock().unwrap().push(parts.concat());
        let next = self.answers.lock().unwrap().pop_front();
        next.unwrap_or(Verdict::Error)
    }
}

async fn scanning(extra: &[(&str, &str)]) -> (World, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let settings = [&HOOK[..], extra].concat();
    let world = world_with(&directory.path().join("blocked"), true, &settings).await;
    (world, directory)
}

fn worker(
    world: &World,
    scanner: &Arc<Fake>,
    extra: &[(&str, &str)],
) -> ScanWorker<
    push_domain::InMemoryStore,
    Arc<push_domain::ManualClock>,
    Arc<push_domain::RecordingNotifier>,
> {
    let settings = [&HOOK[..], extra].concat();
    let files = FilesConfig::from_lookup(&|name| {
        let found = settings.iter().find(|(key, _)| *key == name);
        found.map(|(_, value)| (*value).to_owned())
    })
    .unwrap();
    let bytes = AttachmentBytes::new(
        Arc::new(world.store.clone()),
        None,
        None,
        1 << 20,
        false,
        false,
    )
    .unwrap();
    let scanner: Arc<dyn Scanner> = Arc::clone(scanner) as Arc<dyn Scanner>;
    ScanWorker::new(Arc::clone(&world.svc), bytes, scanner, files.scan)
        .with_retry_delay(Duration::ZERO)
}

fn refusal(status: &Status) -> (Code, ErrorCode, String) {
    let error = error_from_status(status);
    (status.code(), error.code(), error.message)
}

async fn state_of(world: &World, id: AttachmentId) -> ScanState {
    world.store.file_meta(id).await.unwrap().unwrap().scan_state
}

async fn bytes_kept(world: &World, id: AttachmentId) -> bool {
    world.store.get(id, None).await.unwrap().is_some()
}

fn updates(world: &World) -> Vec<Event> {
    let is_update = |event: &Event| matches!(event, Event::EntryUpdated { .. });
    world
        .notifier
        .take()
        .into_iter()
        .filter(is_update)
        .collect()
}

#[tokio::test]
async fn an_upload_waits_for_its_verdict_and_cannot_be_downloaded() {
    let (world, _directory) = scanning(&[]).await;
    let id = world.shared_file("report.pdf", PDF).await;

    assert_eq!(state_of(&world, id).await, ScanState::Pending);
    let refused = world.download(id).await.unwrap_err();
    assert_eq!(
        refusal(&refused),
        (
            Code::FailedPrecondition,
            ErrorCode::ScanPending,
            "scan pending".to_owned()
        )
    );
    let head = DownloadRequest {
        head_only: true,
        ..world.link(id)
    };
    assert_eq!(
        refusal(&world.fetch(head).await.unwrap_err()).2,
        "scan pending"
    );
}

#[tokio::test]
async fn a_clean_verdict_makes_the_download_work_and_delivers_the_entry_again() {
    let (world, _directory) = scanning(&[]).await;
    let id = world.shared_file("report.pdf", PDF).await;
    let scanner = Fake::answering(&[Verdict::Clean]);
    world.notifier.take();

    assert_eq!(worker(&world, &scanner, &[]).work().await, Ok(1));

    let (_, bytes, ended) = world.download(id).await.unwrap();
    assert_eq!(bytes, PDF);
    assert!(ended.is_none());
    assert_eq!(scanner.seen.lock().unwrap().clone(), vec![PDF.to_vec()]);
    let found = updates(&world);
    let [
        Event::EntryUpdated {
            to, attachments, ..
        },
    ] = found.as_slice()
    else {
        panic!("expected one update");
    };
    assert!(to.contains(&world.bob) && to.contains(&world.alice.0));
    assert_eq!(attachments[0].file.scan_state, ScanState::Clean);
    assert_eq!(worker(&world, &scanner, &[]).work().await, Ok(0));
}

#[tokio::test]
async fn an_infected_file_is_blocked_its_bytes_are_deleted_and_both_sides_hear_of_it() {
    let (world, _directory) = scanning(&[]).await;
    let id = world.shared_file("virus.pdf", PDF).await;
    let scanner = Fake::answering(&[Verdict::Infected]);
    world.notifier.take();

    worker(&world, &scanner, &[]).work().await.unwrap();

    let refused = world.download(id).await.unwrap_err();
    assert_eq!(refusal(&refused).0, Code::FailedPrecondition);
    assert_eq!(refusal(&refused).1, ErrorCode::AttachmentBlocked);
    assert_eq!(state_of(&world, id).await, ScanState::Quarantined);
    assert!(!bytes_kept(&world, id).await, "retention 0 deletes at once");
    let found = updates(&world);
    let [
        Event::EntryUpdated {
            to, attachments, ..
        },
    ] = found.as_slice()
    else {
        panic!("expected one update");
    };
    assert!(to.contains(&world.bob) && to.contains(&world.alice.0));
    assert_eq!(attachments[0].file.scan_state, ScanState::Quarantined);
}

#[tokio::test]
async fn quarantined_bytes_stay_for_the_retention_and_go_after_it() {
    let extra = [("PUSH_ATTACHMENT_SCAN_QUARANTINE_RETENTION_DAYS", "7")];
    let (world, _directory) = scanning(&extra).await;
    let id = world.shared_file("virus.pdf", PDF).await;
    let scanner = Fake::answering(&[Verdict::Infected]);
    let worker = worker(&world, &scanner, &extra);

    worker.work().await.unwrap();
    assert!(bytes_kept(&world, id).await);
    world.clock.advance(TimeDelta::days(6));
    worker.work().await.unwrap();
    assert!(bytes_kept(&world, id).await);
    world.clock.advance(TimeDelta::days(1));
    worker.work().await.unwrap();

    assert!(!bytes_kept(&world, id).await);
    assert_eq!(state_of(&world, id).await, ScanState::Quarantined);
}

#[tokio::test]
async fn the_verdict_reaches_the_audit_trail() {
    let (world, _directory) = scanning(&[]).await;
    let id = world.shared_file("virus.pdf", PDF).await;
    let scanner = Fake::answering(&[Verdict::Infected]);

    worker(&world, &scanner, &[]).work().await.unwrap();

    let scans = world.queued(RecordKind::AttachmentScanned).await;
    let [record] = scans.as_slice() else {
        panic!("expected one scan record");
    };
    let Body::Plain(Payload::AttachmentScanned(scanned)) = &record.body else {
        panic!("not a plain attachment.scanned");
    };
    assert_eq!(scanned.attachment_id, id.0);
}

#[tokio::test]
async fn a_scanner_that_keeps_failing_quarantines_the_file_after_its_retries() {
    let (world, _directory) = scanning(&[]).await;
    let id = world.shared_file("report.pdf", PDF).await;
    let scanner = Fake::answering(&[]);

    worker(&world, &scanner, &[]).work().await.unwrap();

    assert_eq!(scanner.calls(), 3, "one try and two retries");
    assert_eq!(state_of(&world, id).await, ScanState::Quarantined);
}

#[tokio::test]
async fn a_scanner_that_recovers_clears_the_file() {
    let (world, _directory) = scanning(&[]).await;
    let id = world.shared_file("report.pdf", PDF).await;
    let scanner = Fake::answering(&[Verdict::Error, Verdict::Clean]);

    worker(&world, &scanner, &[]).work().await.unwrap();

    assert_eq!(scanner.calls(), 2);
    assert_eq!(state_of(&world, id).await, ScanState::Clean);
}

#[tokio::test]
async fn bytes_that_are_gone_or_changed_are_never_cleared() {
    let (world, _directory) = scanning(&[]).await;
    let gone = world.shared_file("a.pdf", PDF).await;
    let changed = world.shared_file("b.pdf", PDF).await;
    world.store.delete(gone).await.unwrap();
    let forged: ByteStream = Box::pin(futures_util::stream::iter([Ok(b"not the file"
        .to_vec()
        .into())]));
    world.store.delete(changed).await.unwrap();
    world.store.put(changed, forged, 12).await.unwrap();
    let scanner = Fake::answering(&[Verdict::Clean, Verdict::Clean, Verdict::Clean]);

    worker(&world, &scanner, &[]).work().await.unwrap();

    assert_eq!(state_of(&world, gone).await, ScanState::Quarantined);
    assert_eq!(state_of(&world, changed).await, ScanState::Quarantined);
}

#[tokio::test]
async fn a_round_takes_no_more_files_than_the_concurrency() {
    let extra = [("PUSH_ATTACHMENT_SCAN_CONCURRENCY", "1")];
    let (world, _directory) = scanning(&extra).await;
    world.shared_file("a.pdf", PDF).await;
    world.shared_file("b.pdf", PDF).await;
    let scanner = Fake::answering(&[Verdict::Clean, Verdict::Clean]);
    let worker = worker(&world, &scanner, &extra);

    assert_eq!(worker.work().await, Ok(1));
    assert_eq!(worker.work().await, Ok(1));
    assert_eq!(worker.work().await, Ok(0));
}

#[tokio::test]
async fn the_worker_scans_until_it_is_stopped() {
    let (world, _directory) = scanning(&[]).await;
    let id = world.shared_file("report.pdf", PDF).await;
    let scanner = Fake::answering(&[Verdict::Clean]);
    let worker = Arc::new(worker(&world, &scanner, &[]));
    let stop = tokio_util::sync::CancellationToken::new();
    let running = tokio::spawn({
        let (worker, stop) = (Arc::clone(&worker), stop.clone());
        async move { worker.run(stop).await }
    });

    while state_of(&world, id).await == ScanState::Pending {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    stop.cancel();
    running.await.unwrap();

    assert_eq!(state_of(&world, id).await, ScanState::Clean);
}

#[tokio::test]
async fn images_wait_only_when_images_are_scanned_too() {
    for (scan_images, expected) in [("false", ScanState::None), ("true", ScanState::Pending)] {
        let extra = [("PUSH_ATTACHMENT_SCAN_IMAGES", scan_images)];
        let (world, _directory) = scanning(&extra).await;

        let id = upload_png(&world).await;

        assert_eq!(state_of(&world, id).await, expected);
    }
}

async fn upload_png(world: &World) -> AttachmentId {
    let mut png = std::io::Cursor::new(Vec::new());
    let image = image::RgbImage::from_pixel(4, 4, image::Rgb([200, 30, 30]));
    image.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let png = png.into_inner();
    let (alice, device) = world.alice;
    let start = UploadStart::image(
        id_bytes(alice.0),
        id_bytes(device.0),
        world.clock.now().timestamp(),
        "image/png",
        Some(png.len() as u64),
    );
    let parts = [
        upload_part::Part::Start(start),
        upload_part::Part::Chunk(png),
    ]
    .into_iter()
    .map(|part| Ok(UploadPart { part: Some(part) }));
    let reply = world
        .attachments
        .upload_parts(futures_util::stream::iter(parts))
        .await
        .unwrap();
    AttachmentId(push_proto::id(&reply.attachment_id).unwrap())
}

#[tokio::test]
async fn quarantined_bytes_are_released_even_after_scanning_is_switched_off() {
    let extra = [("PUSH_ATTACHMENT_SCAN_QUARANTINE_RETENTION_DAYS", "7")];
    let (world, _directory) = scanning(&extra).await;
    let id = world.shared_file("virus.pdf", PDF).await;
    let scanner = Fake::answering(&[Verdict::Infected]);
    worker(&world, &scanner, &extra).work().await.unwrap();
    assert!(bytes_kept(&world, id).await);

    // Scanning is off now: there is no worker, only the release the tasks always run.
    world.clock.advance(TimeDelta::days(7));
    let retention = Duration::from_secs(7 * 86_400);
    let released = super::release::release_due(&world.svc, retention).await;

    assert_eq!(released, Ok(1));
    assert!(!bytes_kept(&world, id).await);
}
#[tokio::test]
async fn a_worker_exists_only_for_a_hook() {
    let (world, _directory) = scanning(&[]).await;
    let bytes = AttachmentBytes::new(
        Arc::new(world.store.clone()),
        None,
        None,
        1 << 20,
        false,
        false,
    )
    .unwrap();
    let settings = |scan: &[(&str, &str)]| {
        let files = FilesConfig::from_lookup(&|name| {
            let found = scan.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| (*value).to_owned())
        });
        let keys = ReloadableSecret::fixed(LinkKeys::build(KEY, None).unwrap());
        AttachmentSettings {
            files: files.unwrap(),
            ..AttachmentSettings::new(keys)
        }
    };
    let tasks = |settings: Option<&AttachmentSettings>| {
        let tasks = super::scan_tasks(&world.svc, &bytes, settings).unwrap();
        (tasks.worker.is_some(), tasks.retention)
    };

    assert_eq!(tasks(None), (false, None));
    let off = tasks(Some(&settings(&[])));
    assert_eq!(
        off,
        (false, Some(Duration::ZERO)),
        "release runs without a hook"
    );
    assert!(tasks(Some(&settings(&HOOK))).0);
}
