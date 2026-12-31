//! Downloads over the `Attachments` API on the in-memory store: what the head says, what is
//! refused and what the stream does when the stored bytes are not the ones that were sent.

use std::path::Path;
use std::sync::Arc;

use chrono::{TimeDelta, TimeZone, Utc};
use futures_util::StreamExt;
use push_audit::record::{AuditRecord, Body, Payload, RecordKind};
use push_audit::{AttachmentMode, AuditConfig, EventFamily};
use push_credentials::ReloadableSecret;
use push_domain::audit::{AuditSettings, AuditTx};
use push_domain::{
    AttachmentId, BlobStore, ClientMsgId, Clock, ContentType, ConversationId, DeviceId,
    InMemoryStore, ManualClock, Messaging, RecordingNotifier, SendMessage, Store, Tx, UserId,
};
use push_proto::internal::v1::attachments_server::Attachments as _;
use push_proto::internal::v1::{
    DownloadCaller, DownloadHead, DownloadRequest, UploadPart, UploadStart, download_part,
    upload_part,
};
use push_proto::v1::{AttachmentKind as WireKind, ErrorCode};
use push_proto::{error_from_status, id_bytes};
use sha2::{Digest, Sha256};
use tonic::{Code, Request, Status};

use crate::attachments::{AttachmentSettings, AttachmentsApi, LinkKeys};
use crate::blocklist::HashBlocklist;
use crate::files_config::FilesConfig;

mod forms;

type Clocked = Arc<ManualClock>;

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj << >> endobj\n%%EOF\n";
const KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";

pub(crate) struct World {
    pub(crate) attachments: AttachmentsApi<InMemoryStore, Clocked, Arc<RecordingNotifier>>,
    pub(crate) svc: Arc<Messaging<InMemoryStore, Clocked, Arc<RecordingNotifier>>>,
    pub(crate) store: InMemoryStore,
    pub(crate) clock: Clocked,
    pub(crate) notifier: Arc<RecordingNotifier>,
    blocklist: Arc<HashBlocklist>,
    pub(crate) alice: (UserId, DeviceId),
    pub(crate) bob: UserId,
    chat: ConversationId,
}

fn audit_settings() -> AuditSettings {
    AuditSettings::new(AuditConfig {
        enabled: true,
        include: vec![EventFamily::Messages, EventFamily::Attachments],
        attachments: AttachmentMode::Hash,
        ..AuditConfig::default()
    })
}

/// Alice and bob in a chat, with a blocklist file at `list` that is read at start.
async fn world(list: &Path, audit: bool) -> World {
    world_with(list, audit, &[]).await
}

/// The same, with the file settings `extra` besides the one that turns files on.
pub(crate) async fn world_with(list: &Path, audit: bool, extra: &[(&str, &str)]) -> World {
    let clock = Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap(),
    ));
    let store = InMemoryStore::default();
    let files = FilesConfig::from_lookup(&|name| {
        let set = extra.iter().find(|(key, _)| *key == name);
        let on = (name == "PUSH_ATTACHMENT_FILES_ENABLED").then(|| "true".to_owned());
        set.map(|(_, value)| (*value).to_owned()).or(on)
    })
    .unwrap();
    let notifier = Arc::new(RecordingNotifier::default());
    let mut messaging = Messaging::new(store.clone(), Arc::clone(&clock), Arc::clone(&notifier))
        .with_attachments(true)
        .with_max_files_per_message(files.max_per_message);
    if audit {
        messaging = messaging.with_audit(audit_settings());
    }
    let svc = Arc::new(messaging);
    let mut settings =
        AttachmentSettings::new(ReloadableSecret::fixed(LinkKeys::build(KEY, None).unwrap()));
    settings.files = files;
    std::fs::write(list, "").unwrap();
    let blocklist = Arc::new(HashBlocklist::load(list).unwrap());
    settings.blocklist = Arc::clone(&blocklist);
    let (alice, bob) = (UserId::new(), UserId::new());
    let device = DeviceId::new();
    svc.device_registered(device, alice).await.unwrap();
    svc.device_registered(DeviceId::new(), bob).await.unwrap();
    svc.contact_request(alice, bob).await.unwrap();
    svc.contact_accept(bob, alice).await.unwrap();
    let chat = svc.open_direct(alice, bob).await.unwrap();
    World {
        attachments: AttachmentsApi::new(Arc::clone(&svc), Some(settings)),
        svc,
        store,
        clock,
        notifier,
        blocklist,
        alice: (alice, device),
        bob,
        chat,
    }
}

impl World {
    /// Alice uploads `bytes` as a file named `name` and sends it to bob.
    pub(crate) async fn shared_file(&self, name: &str, bytes: &[u8]) -> AttachmentId {
        let (alice, device) = self.alice;
        let start = UploadStart {
            kind: WireKind::File.into(),
            file_name: name.to_owned(),
            content_sha256: Sha256::digest(bytes).to_vec(),
            ..UploadStart::image(
                id_bytes(alice.0),
                id_bytes(device.0),
                self.clock.now().timestamp(),
                "application/octet-stream",
                Some(bytes.len() as u64),
            )
        };
        let parts = [
            upload_part::Part::Start(start),
            upload_part::Part::Chunk(bytes.to_vec()),
        ];
        let parts = parts
            .into_iter()
            .map(|part| Ok(UploadPart { part: Some(part) }));
        let reply = self
            .attachments
            .upload_parts(futures_util::stream::iter(parts))
            .await
            .unwrap();
        let id = AttachmentId(push_proto::id(&reply.attachment_id).unwrap());
        self.send(id).await;
        id
    }

    async fn send(&self, attachment: AttachmentId) {
        let (sender, device) = self.alice;
        let message = SendMessage {
            sender,
            device,
            conversation: self.chat,
            client_msg_id: ClientMsgId::new(),
            content_type: ContentType::Text,
            body: b"see".to_vec(),
            client_ts: None,
            attachments: vec![attachment],
            files_allowed: true,
            correlation: None,
            approvals_off: None,
        };
        self.svc.send_message(message).await.unwrap();
    }

    /// Bob's download through a link signed for him.
    pub(crate) fn link(&self, attachment: AttachmentId) -> DownloadRequest {
        let expires = (self.clock.now() + TimeDelta::hours(1)).timestamp_micros();
        let keys = LinkKeys::build(KEY, None).unwrap();
        DownloadRequest {
            attachment_id: id_bytes(attachment.0),
            expires_at: expires,
            user_id: id_bytes(self.bob.0),
            signature: keys.sign(attachment.0, expires, self.bob.0),
            ..DownloadRequest::default()
        }
    }

    /// The head, the bytes that arrived and how the stream ended.
    pub(crate) async fn download(
        &self,
        attachment: AttachmentId,
    ) -> Result<(DownloadHead, Vec<u8>, Option<Status>), Status> {
        self.fetch(self.link(attachment)).await
    }

    async fn download_range(
        &self,
        attachment: AttachmentId,
        range: &str,
    ) -> Result<(DownloadHead, Vec<u8>, Option<Status>), Status> {
        let range = range.to_owned();
        self.fetch(DownloadRequest {
            range,
            ..self.link(attachment)
        })
        .await
    }

    pub(crate) async fn fetch(
        &self,
        request: DownloadRequest,
    ) -> Result<(DownloadHead, Vec<u8>, Option<Status>), Status> {
        let mut stream = self
            .attachments
            .download(Request::new(request))
            .await?
            .into_inner();
        let Some(Ok(first)) = stream.next().await else {
            panic!("no head");
        };
        let Some(download_part::Part::Head(head)) = first.part else {
            panic!("the head is not first");
        };
        let mut bytes = Vec::new();
        while let Some(part) = stream.next().await {
            match part.map(|part| part.part) {
                Ok(Some(download_part::Part::Chunk(chunk))) => bytes.extend(chunk),
                Ok(_) => panic!("a second head"),
                Err(status) => return Ok((head, bytes, Some(status))),
            }
        }
        Ok((head, bytes, None))
    }

    pub(crate) async fn queued(&self, kind: RecordKind) -> Vec<AuditRecord> {
        let mut tx = self.store.begin().await.unwrap();
        let rows = tx.audit_outbox(0, 100).await.unwrap();
        tx.rollback().await.unwrap();
        let wanted = |record: &AuditRecord| record.body.kind() == kind;
        rows.into_iter()
            .map(|row| row.record)
            .filter(wanted)
            .collect()
    }
}

/// Alice's download with her access token.
fn by_token(world: &World, attachment: AttachmentId) -> DownloadRequest {
    let (user, device) = world.alice;
    DownloadRequest {
        attachment_id: id_bytes(attachment.0),
        caller: Some(DownloadCaller {
            user_id: id_bytes(user.0),
            device_id: id_bytes(device.0),
            issued_at: world.clock.now().timestamp(),
        }),
        ..DownloadRequest::default()
    }
}

#[tokio::test]
async fn a_download_with_a_token_records_its_user_and_gets_the_time_of_a_new_link() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), true).await;
    let id = world.shared_file("a.pdf", PDF).await;

    let (head, bytes, ended) = world.fetch(by_token(&world, id)).await.unwrap();

    assert_eq!(bytes, PDF);
    assert!(ended.is_none());
    let new_link = world.clock.now() + TimeDelta::minutes(5);
    assert_eq!(head.link_expires_at, new_link.timestamp_micros());
    let records = world.queued(RecordKind::AttachmentAccessed).await;
    let readers: Vec<_> = records.iter().map(|record| record.actor.id).collect();
    assert_eq!(readers, [world.alice.0.0]);
}

#[tokio::test]
async fn a_download_with_a_token_is_refused_for_blocked_content_and_beside_a_link() {
    let directory = tempfile::tempdir().unwrap();
    let list = directory.path().join("blocked");
    let world = world(&list, false).await;
    let id = world.shared_file("a.pdf", PDF).await;
    let both = DownloadRequest {
        caller: by_token(&world, id).caller,
        ..world.link(id)
    };
    let both = world.fetch(both).await.unwrap_err();
    assert_eq!(both.code(), Code::InvalidArgument);
    let nameless = DownloadRequest {
        attachment_id: vec![1],
        ..by_token(&world, id)
    };
    let nameless = world.fetch(nameless).await.unwrap_err();
    assert_eq!(nameless.code(), Code::NotFound);

    std::fs::write(&list, hex(&digest_of(PDF))).unwrap();
    world.blocklist.reload().unwrap();
    let blocked = world.fetch(by_token(&world, id)).await.unwrap_err();
    let error = error_from_status(&blocked);
    assert_eq!(error.code(), ErrorCode::AttachmentBlocked);
}

fn digest_of(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn a_file_head_names_its_kind_download_name_and_digest() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), false).await;
    let id = world.shared_file("C:\\docs\\Q3 report.pdf.hta", PDF).await;

    let (head, bytes, ended) = world.download(id).await.unwrap();

    assert_eq!(head.kind(), WireKind::File);
    assert_eq!(head.file_name, "Q3 report.pdf.hta.pdf");
    assert_eq!(head.media_type, "application/pdf");
    assert_eq!(head.sha256, digest_of(PDF));
    assert_eq!(bytes, PDF);
    assert!(ended.is_none());
}

#[tokio::test]
async fn a_tampered_stored_object_aborts_the_stream_and_counts_a_failure() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), false).await;
    let id = world.shared_file("a.pdf", PDF).await;
    let mut forged = PDF.to_vec();
    forged[10] ^= 0xFF;
    world.store.delete(id).await.unwrap();
    let body = Box::pin(futures_util::stream::iter([Ok(forged.clone().into())]));
    world
        .store
        .put(id, body, forged.len() as u64)
        .await
        .unwrap();
    let before = crate::verify_stream::render_metrics();

    let (_, bytes, ended) = world.download(id).await.unwrap();

    assert!(bytes.is_empty(), "no tampered byte is handed out");
    assert_eq!(ended.map(|status| status.code()), Some(Code::Unavailable));
    assert_ne!(crate::verify_stream::render_metrics(), before);
}

#[tokio::test]
async fn a_hash_blocklisted_after_the_upload_blocks_the_download() {
    let directory = tempfile::tempdir().unwrap();
    let list = directory.path().join("blocked");
    let world = world(&list, false).await;
    let id = world.shared_file("a.pdf", PDF).await;
    assert!(world.download(id).await.is_ok());

    std::fs::write(&list, hex(&digest_of(PDF))).unwrap();
    world.blocklist.reload().unwrap();

    let refused = world.download(id).await.unwrap_err();
    let error = error_from_status(&refused);
    assert_eq!(error.code(), ErrorCode::AttachmentBlocked);
    assert_eq!(refused.code(), Code::FailedPrecondition);
}

#[tokio::test]
async fn a_download_records_the_reader_when_audit_is_on() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), true).await;
    let id = world.shared_file("a.pdf", PDF).await;
    assert!(
        world
            .queued(RecordKind::AttachmentAccessed)
            .await
            .is_empty()
    );

    world.download(id).await.unwrap();

    let [record] = world
        .queued(RecordKind::AttachmentAccessed)
        .await
        .try_into()
        .unwrap();
    assert_eq!(record.actor.id, world.bob.0);
    let Body::Plain(Payload::AttachmentAccessed(accessed)) = record.body else {
        panic!("not an attachment.accessed");
    };
    assert_eq!(accessed.attachment_id, id.0);
}

#[tokio::test]
async fn a_head_request_records_no_access_and_the_get_after_it_records_one() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), true).await;
    let id = world.shared_file("a.pdf", PDF).await;
    let request = DownloadRequest {
        head_only: true,
        ..world.link(id)
    };
    let mut stream = world
        .attachments
        .download(Request::new(request))
        .await
        .unwrap()
        .into_inner();
    let Some(Ok(first)) = stream.next().await else {
        panic!("no head");
    };
    let Some(download_part::Part::Head(head)) = first.part else {
        panic!("the head is not first");
    };
    assert_eq!((head.size, head.sha256), (PDF.len() as u64, digest_of(PDF)));
    assert!(stream.next().await.is_none(), "a head request has no body");
    assert!(
        world
            .queued(RecordKind::AttachmentAccessed)
            .await
            .is_empty()
    );

    world.download(id).await.unwrap();
    assert_eq!(world.queued(RecordKind::AttachmentAccessed).await.len(), 1);
}

#[tokio::test]
async fn a_head_request_for_a_file_whose_bytes_are_gone_is_not_found_like_the_get() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), false).await;
    let id = world.shared_file("a.pdf", PDF).await;
    world.store.delete(id).await.unwrap();
    let request = DownloadRequest {
        head_only: true,
        ..world.link(id)
    };

    let head = world.attachments.download(Request::new(request)).await;

    assert_eq!(head.err().map(|status| status.code()), Some(Code::NotFound));
    assert_eq!(world.download(id).await.unwrap_err().code(), Code::NotFound);
}

#[tokio::test]
async fn a_head_request_for_an_empty_file_answers_like_the_get() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), false).await;
    let id = world.shared_file("empty.txt", b"").await;
    let request = DownloadRequest {
        head_only: true,
        ..world.link(id)
    };

    let head = world.attachments.download(Request::new(request)).await;

    assert!(head.is_ok(), "{:?}", head.err());
    let (head, bytes, ended) = world.download(id).await.unwrap();
    assert_eq!((head.size, bytes.len(), ended.is_none()), (0, 0, true));
}

#[tokio::test]
async fn a_download_without_audit_records_nothing_and_still_serves() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), false).await;
    let id = world.shared_file("a.pdf", PDF).await;
    world.download(id).await.unwrap();
    assert!(
        world
            .queued(RecordKind::AttachmentAccessed)
            .await
            .is_empty()
    );
}

/// A file of a thousand bytes that is a PDF at its start.
fn thousand() -> Vec<u8> {
    let mut bytes: Vec<u8> = (0..1000).map(|index| (index % 251) as u8).collect();
    bytes[..PDF.len()].copy_from_slice(PDF);
    bytes
}

#[tokio::test]
async fn a_range_is_answered_with_its_bytes_and_the_digest_of_the_whole_file() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), false).await;
    let file = thousand();
    let id = world.shared_file("a.pdf", &file).await;
    let cases = [
        ("bytes=0-99", 0..100),
        ("bytes=990-", 990..1000),
        ("bytes=-10", 990..1000),
        ("bytes=500-5000", 500..1000),
        ("bytes=-5000", 0..1000),
        ("bytes=10-10", 10..11),
    ];
    for (range, expected) in cases {
        let (head, bytes, ended) = world.download_range(id, range).await.unwrap();
        let whole = expected == (0..1000);
        assert_eq!(head.partial, !whole, "{range}");
        assert_eq!(
            bytes,
            file[expected.start as usize..expected.end as usize],
            "{range}"
        );
        assert_eq!(head.size, expected.end - expected.start, "{range}");
        assert_eq!(
            (head.total_size, head.range_start),
            (1000, expected.start),
            "{range}"
        );
        assert_eq!(head.sha256, digest_of(&file), "{range}");
        assert!(ended.is_none() && !head.range_unsatisfiable, "{range}");
    }
}

#[tokio::test]
async fn a_range_that_is_not_one_valid_byte_range_is_ignored() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), false).await;
    let file = thousand();
    let id = world.shared_file("a.pdf", &file).await;
    for range in [
        "bytes=0-1,5-6",
        "bytes=5-1",
        "bytes=a-b",
        "items=0-9",
        "bytes=",
        "0-9",
        "bytes=0-",
    ] {
        let (head, bytes, ended) = world.download_range(id, range).await.unwrap();
        assert!(!head.partial && !head.range_unsatisfiable, "{range}");
        assert_eq!((head.size, head.total_size), (1000, 1000), "{range}");
        assert_eq!(bytes, file, "{range}");
        assert!(ended.is_none(), "{range}");
    }
}

#[tokio::test]
async fn a_range_past_the_end_is_unsatisfiable_and_sends_no_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let world = world(&directory.path().join("blocked"), true).await;
    let id = world.shared_file("a.pdf", &thousand()).await;
    for range in ["bytes=1000-", "bytes=2000-3000", "bytes=-0"] {
        let (head, bytes, ended) = world.download_range(id, range).await.unwrap();
        assert!(head.range_unsatisfiable && !head.partial, "{range}");
        assert_eq!((head.size, head.total_size), (0, 1000), "{range}");
        assert!(bytes.is_empty() && ended.is_none(), "{range}");
    }
    assert!(
        world
            .queued(RecordKind::AttachmentAccessed)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_range_download_still_refuses_blocked_content_and_records_the_access() {
    let directory = tempfile::tempdir().unwrap();
    let list = directory.path().join("blocked");
    let world = world(&list, true).await;
    let file = thousand();
    let id = world.shared_file("a.pdf", &file).await;
    world.download_range(id, "bytes=0-9").await.unwrap();
    assert_eq!(world.queued(RecordKind::AttachmentAccessed).await.len(), 1);

    std::fs::write(&list, hex(&digest_of(&file))).unwrap();
    world.blocklist.reload().unwrap();

    let refused = world.download_range(id, "bytes=0-9").await.unwrap_err();
    assert_eq!(
        error_from_status(&refused).code(),
        ErrorCode::AttachmentBlocked
    );
}
