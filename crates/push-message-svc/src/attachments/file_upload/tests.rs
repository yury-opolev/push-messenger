//! File uploads over the `Attachments` API on the in-memory store: what is stored, what is
//! refused and what a refusal leaves behind.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use futures_util::StreamExt;
use push_credentials::ReloadableSecret;
use push_domain::{
    AttachmentFileStore, AttachmentId, AttachmentKind, AttachmentStore, Clock, DeviceId,
    InMemoryStore, ManualClock, Messaging, RecordingNotifier, ScanState, UserId,
};
use push_proto::internal::v1::{UploadPart, UploadReply, UploadStart, upload_part};
use push_proto::v1::{AttachmentKind as WireKind, ErrorCode};
use push_proto::{error_from_status, id_bytes};
use sha2::{Digest, Sha256};
use tonic::{Code, Status};

use super::super::upload::collect;
use super::*;
use crate::blocklist::HashBlocklist;
use crate::files_config::FilesConfig;

type Clocked = Arc<ManualClock>;

pub(in crate::attachments) const PDF: &[u8] = b"%PDF-1.7\n1 0 obj << >> endobj\n%%EOF\n";

/// A DOS header whose PE offset points at the signature right after it.
fn executable() -> Vec<u8> {
    let mut head = vec![0; 0x44];
    head[..2].copy_from_slice(b"MZ");
    head[0x3C] = 0x40;
    head[0x40..].copy_from_slice(b"PE\0\0");
    head
}

pub(in crate::attachments) fn files(variables: &[(&str, &str)]) -> FilesConfig {
    let mut map: HashMap<String, String> = variables
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    map.insert("PUSH_ATTACHMENT_FILES_ENABLED".into(), "true".into());
    FilesConfig::from_lookup(&|name| map.get(name).cloned()).unwrap()
}

pub(in crate::attachments) struct World {
    pub(in crate::attachments) attachments:
        AttachmentsApi<InMemoryStore, Clocked, Arc<RecordingNotifier>>,
    pub(in crate::attachments) store: InMemoryStore,
    pub(in crate::attachments) clock: Clocked,
    pub(in crate::attachments) user: UserId,
    pub(in crate::attachments) device: DeviceId,
}

pub(in crate::attachments) async fn world(
    files: FilesConfig,
    blocklist: Option<HashBlocklist>,
) -> World {
    let clock = Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap(),
    ));
    let store = InMemoryStore::default();
    let svc = Arc::new(
        Messaging::new(
            store.clone(),
            Arc::clone(&clock),
            Arc::new(RecordingNotifier::default()),
        )
        .with_attachments(true)
        .with_max_files_per_message(files.max_per_message),
    );
    let keys = LinkKeys::build("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=", None);
    let mut settings = AttachmentSettings::new(ReloadableSecret::fixed(keys.unwrap()));
    settings.files = files;
    if let Some(blocklist) = blocklist {
        settings.blocklist = Arc::new(blocklist);
    }
    let (user, device) = (UserId::new(), DeviceId::new());
    svc.device_registered(device, user).await.unwrap();
    World {
        attachments: AttachmentsApi::new(svc, Some(settings)),
        store,
        clock,
        user,
        device,
    }
}

pub(in crate::attachments) fn digest_of(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

/// What a client sends with a file: its name, its bytes and the digest it computed.
struct Sent<'a> {
    name: &'a str,
    bytes: &'a [u8],
    digest: Option<Vec<u8>>,
}

fn sent<'a>(name: &'a str, bytes: &'a [u8]) -> Sent<'a> {
    Sent {
        name,
        bytes,
        digest: Some(digest_of(bytes)),
    }
}

impl World {
    fn start(&self, file: &Sent<'_>) -> UploadStart {
        UploadStart {
            kind: WireKind::File.into(),
            file_name: file.name.to_owned(),
            content_sha256: file.digest.clone().unwrap_or_default(),
            ..UploadStart::image(
                id_bytes(self.user.0),
                id_bytes(self.device.0),
                self.clock.now().timestamp(),
                "application/octet-stream",
                Some(file.bytes.len() as u64),
            )
        }
    }

    async fn send_parts(&self, start: UploadStart, bytes: &[u8]) -> Result<UploadReply, Status> {
        let mut parts = vec![UploadPart {
            part: Some(upload_part::Part::Start(start)),
        }];
        parts.extend(bytes.chunks(64 * 1024).map(|bytes| UploadPart {
            part: Some(upload_part::Part::Chunk(bytes.to_vec())),
        }));
        self.attachments
            .upload_parts(futures_util::stream::iter(parts.into_iter().map(Ok)))
            .await
    }

    async fn upload(&self, file: Sent<'_>) -> Result<UploadReply, Status> {
        self.send_parts(self.start(&file), file.bytes).await
    }

    pub(in crate::attachments) async fn stored_bytes(&self, id: AttachmentId) -> Option<Vec<u8>> {
        let mut read = push_domain::BlobStore::get(&self.store, id, None)
            .await
            .unwrap()?;
        let mut data = Vec::new();
        while let Some(part) = read.body.next().await {
            data.extend_from_slice(&part.unwrap());
        }
        Some(data)
    }

    /// Nothing of an upload remains: no row and no counted upload.
    pub(in crate::attachments) async fn assert_nothing_stored(&self) {
        assert_eq!(self.store.storage_used(self.user).await, Ok(0));
        let usage = self.store.quota_usage(self.user, self.clock.now()).await;
        assert_eq!(usage.unwrap().uploads_last_hour, 0);
    }
}

pub(in crate::attachments) fn refusal(status: &Status) -> (Code, ErrorCode, String) {
    let error = error_from_status(status);
    (status.code(), error.code(), error.message)
}

fn id_of(reply: &UploadReply) -> AttachmentId {
    AttachmentId(push_proto::id(&reply.attachment_id).unwrap())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn a_file_is_stored_byte_for_byte_with_its_name_type_and_digest() {
    let world = world(files(&[]), None).await;
    let reply = world
        .upload(sent("C:\\docs\\Quarterly\u{202E} Report.pdf", PDF))
        .await
        .unwrap();

    assert_eq!(reply.media_type, "application/pdf");
    assert_eq!(reply.size, PDF.len() as u64);
    let id = id_of(&reply);
    let stored = world.store.get(id).await.unwrap().unwrap();
    assert_eq!(stored.sha256, digest_of(PDF));
    assert_eq!(stored.file.kind, AttachmentKind::File);
    assert_eq!(stored.file.file_name, "Quarterly Report.pdf");
    assert_eq!(stored.file.scan_state, ScanState::None);
    assert_eq!(stored.file.upload_sha256, Some(digest_of(PDF)));
    assert_eq!(world.stored_bytes(id).await.as_deref(), Some(PDF));
}

#[tokio::test]
async fn a_wrong_digest_stores_nothing() {
    let world = world(files(&[]), None).await;
    let wrong = Sent {
        digest: Some(digest_of(b"other")),
        ..sent("a.pdf", PDF)
    };
    let status = world.upload(wrong).await.unwrap_err();
    assert_eq!(
        refusal(&status),
        (
            Code::InvalidArgument,
            ErrorCode::Invalid,
            "digest mismatch".to_owned()
        )
    );
    world.assert_nothing_stored().await;
}

#[tokio::test]
async fn a_missing_digest_is_refused_unless_the_setting_is_off() {
    let world = world(files(&[]), None).await;
    let bare = Sent {
        digest: None,
        ..sent("a.pdf", PDF)
    };
    let status = world.upload(bare).await.unwrap_err();
    assert_eq!(refusal(&status).2, "digest required");
    world.assert_nothing_stored().await;

    let relaxed = files(&[("PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST", "false")]);
    let world = self::world(relaxed, None).await;
    let bare = Sent {
        digest: None,
        ..sent("a.pdf", PDF)
    };
    let reply = world.upload(bare).await.unwrap();
    let stored = world.store.get(id_of(&reply)).await.unwrap().unwrap();
    assert_eq!(stored.sha256, digest_of(PDF));
}

#[tokio::test]
async fn an_executable_is_refused_even_under_a_pdf_name_unless_explicitly_allowed() {
    let world = world(files(&[]), None).await;
    let status = world
        .upload(sent("report.pdf", &executable()))
        .await
        .unwrap_err();
    assert_eq!(refusal(&status).2, "type not allowed");
    world.assert_nothing_stored().await;

    let exe = "application/vnd.microsoft.portable-executable";
    let allowed = files(&[
        ("PUSH_ATTACHMENT_FILES_ALLOW", exe),
        ("PUSH_ATTACHMENT_FILES_OVERRIDE_ALWAYS_DENY", "true"),
    ]);
    let world = self::world(allowed, None).await;
    let reply = world.upload(sent("tool.exe", &executable())).await.unwrap();
    assert_eq!(reply.media_type, exe);
}

#[tokio::test]
async fn plain_text_under_a_script_extension_is_refused_unless_scripts_are_allowed_on_purpose() {
    let world = world(files(&[]), None).await;
    for name in ["invoice.hta", "x.bat", "run.ps1"] {
        let status = world.upload(sent(name, b"echo hello\n")).await.unwrap_err();
        assert_eq!(refusal(&status).2, "type not allowed", "{name}");
    }
    world.assert_nothing_stored().await;
    let plain = world.upload(sent("notes.txt", b"echo hello\n")).await;
    assert_eq!(plain.unwrap().media_type, "text/plain");

    let allowed = files(&[
        ("PUSH_ATTACHMENT_FILES_ALLOW", "application/x-bat"),
        ("PUSH_ATTACHMENT_FILES_OVERRIDE_ALWAYS_DENY", "true"),
    ]);
    let world = self::world(allowed, None).await;
    let reply = world.upload(sent("x.bat", b"echo hello\n")).await.unwrap();
    assert_eq!(reply.media_type, "application/x-bat");
}

#[tokio::test]
async fn a_blocklisted_digest_is_refused_and_stores_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("blocked");
    std::fs::write(&path, hex(&digest_of(PDF))).unwrap();
    let blocklist = HashBlocklist::load(&path).unwrap();
    let world = world(files(&[]), Some(blocklist)).await;

    let status = world.upload(sent("a.pdf", PDF)).await.unwrap_err();
    assert_eq!(
        refusal(&status),
        (
            Code::InvalidArgument,
            ErrorCode::AttachmentBlocked,
            "blocked content".to_owned()
        )
    );
    world.assert_nothing_stored().await;
}

#[tokio::test]
async fn a_file_over_the_storage_quota_names_the_bytes_that_remain_and_stores_nothing() {
    let limits = [("PUSH_ATTACHMENT_STORAGE_PER_USER_BYTES", "100")];
    let world = world(files(&limits), None).await;
    let big = vec![b'a'; 60];
    world.upload(sent("a.txt", &big)).await.unwrap();

    let status = world.upload(sent("b.txt", &big)).await.unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted);
    let error = error_from_status(&status);
    assert_eq!(
        (error.code(), push_proto::remaining_bytes(&status)),
        (ErrorCode::Rejected, Some(40))
    );
    assert_eq!(world.store.storage_used(world.user).await, Ok(60));
}

#[tokio::test]
async fn a_file_over_the_largest_size_is_too_large_and_files_off_are_not_available() {
    let world = world(files(&[("PUSH_ATTACHMENT_MAX_FILE_BYTES", "10")]), None).await;
    let status = world.upload(sent("a.txt", &[b'a'; 11])).await.unwrap_err();
    assert_eq!(status.code(), Code::OutOfRange);
    world.assert_nothing_stored().await;

    let off = FilesConfig {
        enabled: false,
        ..FilesConfig::default()
    };
    let world = self::world(off, None).await;
    let status = world.upload(sent("a.pdf", PDF)).await.unwrap_err();
    assert_eq!(status.code(), Code::FailedPrecondition);
}

#[tokio::test]
async fn a_declared_size_that_differs_from_the_body_is_a_mismatch() {
    let world = world(files(&[]), None).await;
    let file = sent("a.pdf", PDF);
    let start = UploadStart {
        declared_size: PDF.len() as u64 + 1,
        ..world.start(&file)
    };
    let status = world.send_parts(start, PDF).await.unwrap_err();
    assert_eq!(refusal(&status).2, "digest mismatch");
    world.assert_nothing_stored().await;
}

#[tokio::test]
async fn a_file_upload_takes_the_file_slot_not_the_image_one() {
    let one = [("PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS", "1")];
    let world = world(files(&one), None).await;
    let _held = Arc::clone(&world.attachments.file_buffers)
        .try_acquire_owned()
        .unwrap();
    let status = world.upload(sent("a.pdf", PDF)).await.unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted);
}

fn png() -> Vec<u8> {
    let image = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([x as u8 * 30, y as u8 * 30, 7]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

impl World {
    async fn upload_image(&self, bytes: &[u8], digest: Vec<u8>) -> Result<UploadReply, Status> {
        let start = UploadStart {
            content_sha256: digest,
            ..UploadStart::image(
                id_bytes(self.user.0),
                id_bytes(self.device.0),
                self.clock.now().timestamp(),
                "image/png",
                Some(bytes.len() as u64),
            )
        };
        self.send_parts(start, bytes).await
    }
}

#[tokio::test]
async fn an_image_keeps_the_digest_of_the_upload_beside_the_stored_one() {
    let world = world(FilesConfig::default(), None).await;
    let original = png();
    let reply = world
        .upload_image(&original, digest_of(&original))
        .await
        .unwrap();
    let stored = world.store.get(id_of(&reply)).await.unwrap().unwrap();
    assert_eq!(stored.file.kind, AttachmentKind::Image);
    assert_eq!(stored.file.upload_sha256, Some(digest_of(&original)));

    let status = world
        .upload_image(&original, digest_of(b"other"))
        .await
        .unwrap_err();
    assert_eq!(refusal(&status).2, "digest mismatch");
}

#[tokio::test]
async fn an_image_counts_against_the_storage_quota() {
    let limits = [("PUSH_ATTACHMENT_STORAGE_PER_USER_BYTES", "1")];
    let world = world(files(&limits), None).await;
    let status = world.upload_image(&png(), Vec::new()).await.unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted);
    assert_eq!(push_proto::remaining_bytes(&status), Some(1));
    world.assert_nothing_stored().await;
}

#[tokio::test]
async fn the_body_is_reserved_once_at_its_declared_size_and_never_doubled() {
    let chunks = |count: usize| {
        futures_util::stream::iter((0..count).map(|_| {
            Ok(UploadPart {
                part: Some(upload_part::Part::Chunk(vec![1; 1000])),
            })
        }))
    };
    let known = collect(chunks(3), Some(3000), 4000).await;
    assert_eq!(known.unwrap().capacity(), 3000);
    let unknown = collect(chunks(3), None, 3500).await;
    let unknown = unknown.unwrap();
    assert!(unknown.capacity() <= 3500, "{}", unknown.capacity());
    let over = collect(chunks(5), Some(3000), 4000).await;
    assert_eq!(over.unwrap_err().code(), Code::OutOfRange);
}
