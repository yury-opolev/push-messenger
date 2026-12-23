//! Streamed file uploads: what stays in flight, what a refusal after the whole body leaves
//! behind, and what is read before a refusal that needs no body.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use chrono::{TimeDelta, TimeZone, Utc};
use futures_util::{Stream, StreamExt, stream};
use push_blob::provider::ObjectBlobStore;
use push_credentials::ReloadableSecret;
use push_domain::{
    AttachmentFileStore, AttachmentId, BlobPage, BlobRead, BlobStore, ByteStream, DeviceId,
    DomainResult, InMemoryStore, ManualClock, Messaging, RecordingNotifier, UserId,
};
use push_proto::id_bytes;
use push_proto::internal::v1::{UploadPart, UploadStart, upload_part};
use push_proto::v1::{AttachmentKind as WireKind, ErrorCode};
use sha2::{Digest, Sha256};
use tonic::{Code, Status};

use super::super::super::*;
use crate::files_config::FilesConfig;

const MIB: u64 = 1024 * 1024;
const GATEWAY_CHANNEL_DEPTH: u64 = 4;
const PDF_HEAD: &[u8] = b"%PDF-1.7\n";

type Clocked = Arc<ManualClock>;
type Api = AttachmentsApi<InMemoryStore, Clocked, Arc<RecordingNotifier>>;

/// An object store on the filesystem that counts the bytes its writes have taken.
struct Counting {
    inner: ObjectBlobStore,
    taken: Arc<AtomicU64>,
}

#[async_trait]
impl BlobStore for Counting {
    async fn put(&self, id: AttachmentId, body: ByteStream, max_bytes: u64) -> DomainResult<u64> {
        let taken = Arc::clone(&self.taken);
        let counted = body.inspect(move |part| {
            if let Ok(part) = part {
                taken.fetch_add(part.len() as u64, Ordering::SeqCst);
            }
        });
        self.inner.put(id, Box::pin(counted), max_bytes).await
    }

    async fn get(
        &self,
        id: AttachmentId,
        range: Option<std::ops::Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        self.inner.get(id, range).await
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        self.inner.delete(id).await
    }

    async fn list(
        &self,
        before: chrono::DateTime<Utc>,
        page: Option<String>,
    ) -> DomainResult<BlobPage> {
        self.inner.list(before, page).await
    }
}

/// An object store that is down: its writes fail before they read any of the body.
struct Down;

#[async_trait]
impl BlobStore for Down {
    async fn put(&self, _: AttachmentId, _: ByteStream, _: u64) -> DomainResult<u64> {
        Err(push_domain::DomainError::Store("the store is down".into()))
    }

    async fn get(
        &self,
        _: AttachmentId,
        _: Option<std::ops::Range<u64>>,
    ) -> DomainResult<Option<BlobRead>> {
        Ok(None)
    }

    async fn delete(&self, _: AttachmentId) -> DomainResult<()> {
        Ok(())
    }

    async fn list(&self, _: chrono::DateTime<Utc>, _: Option<String>) -> DomainResult<BlobPage> {
        Ok(BlobPage {
            ids: Vec::new(),
            next: None,
        })
    }
}

struct World {
    api: Api,
    messaging: Arc<Messaging<InMemoryStore, Clocked, Arc<RecordingNotifier>>>,
    store: InMemoryStore,
    clock: Clocked,
    objects: Arc<Counting>,
    taken: Arc<AtomicU64>,
    _root: tempfile::TempDir,
}

fn files(maximum: u64, uploads: u64) -> FilesConfig {
    let variables: HashMap<&str, String> = HashMap::from([
        ("PUSH_ATTACHMENT_FILES_ENABLED", "true".to_owned()),
        ("PUSH_ATTACHMENT_STORE", "object-store".to_owned()),
        (
            "PUSH_ATTACHMENT_STORE_URL",
            "file:///var/lib/push".to_owned(),
        ),
        ("PUSH_ATTACHMENT_ALLOW_UNENCRYPTED", "true".to_owned()),
        ("PUSH_ATTACHMENT_MAX_FILE_BYTES", maximum.to_string()),
        (
            "PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS",
            uploads.to_string(),
        ),
    ]);
    FilesConfig::from_lookup(&|name| variables.get(name).cloned()).unwrap()
}

fn settings(files: FilesConfig) -> AttachmentSettings {
    let keys = LinkKeys::build("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=", None);
    let mut settings = AttachmentSettings::new(ReloadableSecret::fixed(keys.unwrap()));
    settings.files = files;
    settings
}

fn world(files: FilesConfig) -> World {
    let clock = Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap(),
    ));
    let store = InMemoryStore::default();
    let messaging = Arc::new(
        Messaging::new(
            store.clone(),
            Arc::clone(&clock),
            Arc::new(RecordingNotifier::default()),
        )
        .with_attachments(true)
        .with_max_files_per_message(files.max_per_message),
    );
    let settings = settings(files);
    let root = tempfile::tempdir().unwrap();
    let taken = Arc::new(AtomicU64::new(0));
    let objects = Arc::new(Counting {
        inner: ObjectBlobStore::local(root.path()).unwrap(),
        taken: Arc::clone(&taken),
    });
    let bytes = crate::AttachmentBytes::new(
        Arc::new(store.clone()),
        Some(Arc::clone(&objects) as Arc<dyn BlobStore>),
        None,
        4 * 1024 * 1024,
        false,
        false,
    )
    .unwrap();
    World {
        api: AttachmentsApi::new(Arc::clone(&messaging), Some(settings)).with_bytes(bytes),
        messaging,
        store,
        clock,
        objects,
        taken,
        _root: root,
    }
}

impl World {
    async fn user(&self) -> (UserId, DeviceId) {
        let (user, device) = (UserId::new(), DeviceId::new());
        self.messaging
            .device_registered(device, user)
            .await
            .unwrap();
        (user, device)
    }

    fn start(&self, who: (UserId, DeviceId), length: Option<u64>, digest: &[u8]) -> UploadPart {
        let start = UploadStart {
            kind: WireKind::File.into(),
            file_name: "report.pdf".to_owned(),
            content_sha256: digest.to_vec(),
            ..UploadStart::image(
                id_bytes(who.0.0),
                id_bytes(who.1.0),
                self.clock.now().timestamp(),
                "application/pdf",
                length,
            )
        };
        UploadPart {
            part: Some(upload_part::Part::Start(start)),
        }
    }

    async fn leftovers(&self) -> usize {
        // The store notes the real time, not the one of `clock`.
        let later = Utc::now() + TimeDelta::hours(1);
        self.objects.list(later, None).await.unwrap().ids.len()
    }
}

/// The chunk at `offset` of a generated file of `size` bytes: a PDF head, then filler.
fn chunk_at(offset: u64, size: u64) -> Vec<u8> {
    let mut chunk = vec![b'a'; (size - offset).min(64 * 1024) as usize];
    if offset == 0 {
        let head = PDF_HEAD.len().min(chunk.len());
        chunk[..head].copy_from_slice(&PDF_HEAD[..head]);
    }
    chunk
}

fn generated_digest(size: u64) -> Vec<u8> {
    let mut hasher = Sha256::new();
    let mut offset = 0;
    while offset < size {
        let chunk = chunk_at(offset, size);
        hasher.update(&chunk);
        offset += chunk.len() as u64;
    }
    hasher.finalize().to_vec()
}

/// The start, then a generated body that is not held anywhere; `produced` counts its bytes
/// as they are taken, and `peak` is the most `produced` ever led `taken` by.
fn generated(
    start: UploadPart,
    size: u64,
    flow: (Arc<AtomicU64>, Arc<AtomicU64>, Arc<AtomicU64>),
) -> impl Stream<Item = Result<UploadPart, Status>> + Unpin + Send + 'static {
    let (produced, taken, peak) = flow;
    let body = stream::unfold(0, move |offset| {
        let (produced, taken, peak) = (produced.clone(), taken.clone(), peak.clone());
        async move {
            if offset >= size {
                return None;
            }
            let chunk = chunk_at(offset, size);
            let now = produced.fetch_add(chunk.len() as u64, Ordering::SeqCst) + chunk.len() as u64;
            let ahead = now - taken.load(Ordering::SeqCst).min(now);
            peak.fetch_max(ahead, Ordering::SeqCst);
            let next = offset + chunk.len() as u64;
            let part = UploadPart {
                part: Some(upload_part::Part::Chunk(chunk)),
            };
            Some((Ok(part), next))
        }
    });
    Box::pin(stream::once(async { Ok(start) }).chain(body))
}

fn plain(
    start: UploadPart,
    bytes: Vec<u8>,
) -> impl Stream<Item = Result<UploadPart, Status>> + Unpin + Send + 'static {
    let chunk = UploadPart {
        part: Some(upload_part::Part::Chunk(bytes)),
    };
    stream::iter(vec![Ok(start), Ok(chunk)])
}

fn refusal(status: &Status) -> (Code, ErrorCode, String) {
    let error = push_proto::error_from_status(status);
    (status.code(), error.code(), error.message)
}

#[tokio::test]
async fn three_files_of_the_largest_size_stream_with_nothing_held_between_the_reader_and_the_store()
{
    let size = 250 * MIB;
    let world = Arc::new(world(files(size, 3)));
    let digest = generated_digest(size);
    let (produced, peak) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let mut uploads = Vec::new();
    for _ in 0..3 {
        let who = world.user().await;
        let start = world.start(who, Some(size), &digest);
        let flow = (produced.clone(), world.taken.clone(), peak.clone());
        let world = Arc::clone(&world);
        uploads.push(tokio::spawn(async move {
            world.api.upload_parts(generated(start, size, flow)).await
        }));
    }
    for upload in uploads {
        let reply = upload.await.unwrap().unwrap();
        assert_eq!(
            (reply.size, reply.media_type.as_str()),
            (size, "application/pdf")
        );
    }
    assert_eq!(world.taken.load(Ordering::SeqCst), 3 * size);
    let bound = 3 * GATEWAY_CHANNEL_DEPTH * 64 * 1024;
    assert!(
        peak.load(Ordering::SeqCst) <= bound,
        "peak {peak:?} over {bound}"
    );
}

#[tokio::test]
async fn a_refusal_after_the_whole_body_leaves_no_object_and_no_row() {
    let world = world(files(10 * MIB, 2));
    let who = world.user().await;
    let body = chunk_at(0, 4096);
    let wrong = Sha256::digest(b"other").to_vec();
    let right = Sha256::digest(&body).to_vec();
    let mut executable = vec![0; 0x44];
    executable[..2].copy_from_slice(b"MZ");
    executable[0x3C] = 0x40;
    executable[0x40..].copy_from_slice(b"PE\0\0");
    let cases = [
        (body.clone(), wrong, Some(4096), "digest mismatch"),
        (body.clone(), right.clone(), Some(4000), "digest mismatch"),
        (body.clone(), right, Some(5000), "digest mismatch"),
        (
            executable.clone(),
            Sha256::digest(&executable).to_vec(),
            Some(0x44),
            "type not allowed",
        ),
    ];
    for (bytes, digest, length, reason) in cases {
        let start = world.start(who, length, &digest);
        let status = world
            .api
            .upload_parts(plain(start, bytes))
            .await
            .unwrap_err();
        assert_eq!(refusal(&status).2, reason);
        assert_eq!(world.leftovers().await, 0, "{reason} {length:?}");
        assert_eq!(world.store.storage_used(who.0).await, Ok(0));
    }
}

#[tokio::test]
async fn a_missing_digest_is_refused_before_any_of_the_body_is_read() {
    let world = world(files(10 * MIB, 2));
    let who = world.user().await;
    let produced = Arc::new(AtomicU64::new(0));
    let flow = (produced.clone(), world.taken.clone(), Arc::default());
    let start = world.start(who, Some(MIB), &[]);
    let status = world
        .api
        .upload_parts(generated(start, MIB, flow))
        .await
        .unwrap_err();
    assert_eq!(refusal(&status).2, "digest required");
    assert_eq!(produced.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_file_without_a_declared_length_is_buffered_and_stored() {
    let world = world(files(10 * MIB, 2));
    let who = world.user().await;
    let body = chunk_at(0, 4096);
    let start = world.start(who, None, &Sha256::digest(&body));
    let reply = world.api.upload_parts(plain(start, body)).await.unwrap();
    assert_eq!(reply.size, 4096);
    assert_eq!(world.leftovers().await, 1);
}

#[tokio::test]
async fn a_body_that_breaks_off_stores_nothing() {
    let world = world(files(10 * MIB, 2));
    let who = world.user().await;
    let body = chunk_at(0, 4096);
    let start = world.start(who, Some(8192), &Sha256::digest(&body));
    let chunk = UploadPart {
        part: Some(upload_part::Part::Chunk(body)),
    };
    let parts = stream::iter(vec![Ok(start), Ok(chunk), Err(Status::cancelled("gone"))]);
    let status = world.api.upload_parts(parts).await.unwrap_err();
    assert_eq!(status.code(), Code::Cancelled);
    assert_eq!(world.leftovers().await, 0);
}

#[tokio::test]
async fn a_store_that_fails_before_reading_the_body_is_unavailable_not_a_digest_mismatch() {
    let world = world(files(10 * MIB, 2));
    let who = world.user().await;
    let bytes = crate::AttachmentBytes::new(
        Arc::new(world.store.clone()),
        Some(Arc::new(Down) as Arc<dyn BlobStore>),
        None,
        4 * 1024 * 1024,
        false,
        false,
    )
    .unwrap();
    let api = AttachmentsApi::new(
        Arc::clone(&world.messaging),
        Some(settings(files(10 * MIB, 2))),
    )
    .with_bytes(bytes);
    let body = chunk_at(0, 4096);
    let start = world.start(who, Some(4096), &Sha256::digest(&body));
    let status = api.upload_parts(plain(start, body)).await.unwrap_err();
    assert_eq!(status.code(), Code::Unavailable);
}

#[test]
fn only_definite_refusals_delete_written_bytes() {
    use push_domain::{DomainError, StorageLimit};
    let definite = [
        DomainError::RateLimited { retry_after_s: 1 },
        DomainError::StorageExceeded {
            limit: StorageLimit::Total,
            remaining: 0,
        },
        DomainError::AttachmentBlocked,
    ];
    assert!(definite.iter().all(super::certain));
    assert!(!super::certain(&DomainError::Store(
        "commit unknown".into()
    )));
    assert!(!super::certain(&DomainError::Conflict));
}
