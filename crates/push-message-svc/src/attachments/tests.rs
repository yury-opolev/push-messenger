//! Uploads, links, downloads and the attachments on Deliver, over the gRPC APIs on the
//! in-memory store.

use std::io::Cursor;
use std::sync::Arc;

use chrono::{TimeDelta, TimeZone, Utc};
use futures_util::StreamExt;
use push_credentials::{ReloadableSecret, SecretReloader};
use push_domain::{
    AttachmentId, AttachmentStore, ClientMsgId, Clock, ConversationId, DeviceId, InMemoryStore,
    ManualClock, Messaging, Quota, RecordingNotifier, UserId,
};
use push_proto::internal::v1::attachments_server::Attachments as AttachmentsRpc;
use push_proto::internal::v1::messaging_server::Messaging as MessagingRpc;
use push_proto::internal::v1::{
    DeleteRequest, DownloadHead, DownloadRequest, EditRequest, IdentifyRequest, RequestCall,
    SendRequest, SyncRequest, UploadPart, UploadReply, UploadStart, download_part, upload_part,
};
use push_proto::v1::{
    self, AttachmentLink, AttachmentLinkReply, AttachmentRef, Capability, ContentType, Deliver,
    ErrorCode, FetchHistory, SendAck, delete, edit, request, response,
};
use push_proto::{error_from_status, id, id_bytes};
use sha2::{Digest, Sha256};
use tonic::{Code, Request, Status};
use uuid::Uuid;

use super::*;
use crate::grpc::MessagingApi;
use crate::owners::AgentOwnersApi;
use push_proto::internal::v1::agent_owners_server::AgentOwners as _;
use push_proto::internal::v1::{AgentAttachmentLinkRequest, AgentHistoryRequest, AgentRef};

type Clocked = Arc<ManualClock>;
type Svc = Messaging<InMemoryStore, Clocked, Arc<RecordingNotifier>>;

fn key(byte: u8) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode([byte; 32])
}

fn keys(primary: u8, secondary: Option<u8>) -> LinkKeys {
    LinkKeys::build(&key(primary), secondary.map(key).as_deref()).unwrap()
}

fn settings(keys: LinkKeys) -> AttachmentSettings {
    AttachmentSettings::new(ReloadableSecret::fixed(keys))
}

struct World {
    api: MessagingApi<InMemoryStore, Clocked, Arc<RecordingNotifier>>,
    attachments: AttachmentsApi<InMemoryStore, Clocked, Arc<RecordingNotifier>>,
    svc: Arc<Svc>,
    store: InMemoryStore,
    clock: Clocked,
}

fn world_with(settings: Option<AttachmentSettings>) -> World {
    let clock = Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap(),
    ));
    let store = InMemoryStore::default();
    let svc = Arc::new(
        Messaging::new(
            store.clone(),
            Arc::clone(&clock),
            Arc::new(RecordingNotifier::default()),
        )
        .with_attachments(settings.is_some()),
    );
    let mut api = MessagingApi::new(Arc::clone(&svc));
    if let Some(settings) = &settings {
        api = api.with_attachments(settings.clone());
    }
    World {
        api,
        attachments: AttachmentsApi::new(Arc::clone(&svc), settings),
        svc,
        store,
        clock,
    }
}

fn world() -> World {
    world_with(Some(settings(keys(1, None))))
}

async fn data(store: &InMemoryStore, id: AttachmentId) -> Option<Vec<u8>> {
    let mut read = push_domain::BlobStore::get(store, id, None)
        .await
        .unwrap()?;
    let mut data = Vec::new();
    while let Some(part) = read.body.next().await {
        data.extend_from_slice(&part.unwrap());
    }
    Some(data)
}

#[derive(Clone, Copy)]
struct Person {
    user: UserId,
    device: DeviceId,
}

impl World {
    async fn person(&self) -> Person {
        let person = Person {
            user: UserId::new(),
            device: DeviceId::new(),
        };
        self.svc
            .device_registered(person.device, person.user)
            .await
            .unwrap();
        person
    }

    async fn chat(&self) -> (Person, Person, ConversationId) {
        let (alice, bob) = (self.person().await, self.person().await);
        self.svc
            .contact_request(alice.user, bob.user)
            .await
            .unwrap();
        self.svc.contact_accept(bob.user, alice.user).await.unwrap();
        let chat = self.svc.open_direct(alice.user, bob.user).await.unwrap();
        (alice, bob, chat)
    }

    fn start(&self, person: &Person, content_length: Option<u64>) -> UploadPart {
        UploadPart {
            part: Some(upload_part::Part::Start(UploadStart {
                user_id: id_bytes(person.user.0),
                device_id: id_bytes(person.device.0),
                issued_at: self.clock.now().timestamp(),
                declared_type: "image/png".into(),
                content_length,
            })),
        }
    }

    async fn upload_parts(&self, parts: Vec<UploadPart>) -> Result<UploadReply, Status> {
        self.attachments
            .upload_parts(futures_util::stream::iter(parts.into_iter().map(Ok)))
            .await
    }

    /// Uploads `bytes` in 64 KiB chunks, declaring their length.
    async fn upload(&self, person: &Person, bytes: &[u8]) -> Result<UploadReply, Status> {
        let mut parts = vec![self.start(person, Some(bytes.len() as u64))];
        parts.extend(bytes.chunks(64 * 1024).map(chunk));
        self.upload_parts(parts).await
    }

    async fn send(
        &self,
        from: &Person,
        conversation: ConversationId,
        caption: &str,
        attachments: &[Vec<u8>],
    ) -> Result<SendAck, Status> {
        let request = SendRequest {
            user_id: id_bytes(from.user.0),
            device_id: id_bytes(from.device.0),
            send: Some(v1::Send {
                client_msg_id: id_bytes(ClientMsgId::new().0),
                conversation_id: id_bytes(conversation.0),
                content_type: ContentType::Text.into(),
                body: caption.as_bytes().to_vec(),
                attachments: attachments
                    .iter()
                    .map(|id| AttachmentRef {
                        attachment_id: id.clone(),
                    })
                    .collect(),
                ..Default::default()
            }),
        };
        self.api
            .send(Request::new(request))
            .await
            .map(|response| response.into_inner())
    }

    async fn sync(&self, device: DeviceId) -> Vec<Deliver> {
        self.api
            .sync(Request::new(SyncRequest {
                device_id: id_bytes(device.0),
                limit: 0,
            }))
            .await
            .unwrap()
            .into_inner()
            .entries
    }

    async fn request(&self, from: &Person, body: request::Body) -> Result<response::Body, Status> {
        let call = RequestCall {
            user_id: id_bytes(from.user.0),
            request: Some(v1::Request {
                request_id: 7,
                body: Some(body),
            }),
        };
        let response = self.api.request(Request::new(call)).await?.into_inner();
        Ok(response.body.unwrap())
    }

    async fn link(
        &self,
        from: &Person,
        message: &[u8],
        attachment: &[u8],
    ) -> Result<AttachmentLinkReply, Status> {
        let body = request::Body::AttachmentLink(AttachmentLink {
            message_id: message.to_vec(),
            attachment_id: attachment.to_vec(),
        });
        match self.request(from, body).await? {
            response::Body::AttachmentLink(reply) => Ok(reply),
            other => panic!("not a link: {other:?}"),
        }
    }

    /// Downloads through `request`: the head and the bytes, or the refusal.
    async fn download(&self, request: DownloadRequest) -> Result<(DownloadHead, Vec<u8>), Status> {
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
            let Some(download_part::Part::Chunk(chunk)) = part?.part else {
                panic!("a second head");
            };
            assert!(chunk.len() <= 64 * 1024);
            bytes.extend(chunk);
        }
        Ok((head, bytes))
    }

    /// Alice's message to bob with one uploaded image of `bytes`: the ack and the upload.
    async fn image_message(
        &self,
        bytes: &[u8],
    ) -> (Person, Person, ConversationId, SendAck, UploadReply) {
        let (alice, bob, chat) = self.chat().await;
        let uploaded = self.upload(&alice, bytes).await.unwrap();
        let ack = self
            .send(
                &alice,
                chat,
                "look",
                std::slice::from_ref(&uploaded.attachment_id),
            )
            .await
            .unwrap();
        (alice, bob, chat, ack, uploaded)
    }
}

fn chunk(bytes: &[u8]) -> UploadPart {
    UploadPart {
        part: Some(upload_part::Part::Chunk(bytes.to_vec())),
    }
}

/// A PNG of `width` × `height` noisy pixels (noise keeps it large).
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut seed = 0x2545_f491_u32;
    let image = image::RgbImage::from_fn(width, height, |_, _| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let [r, g, b, _] = seed.to_le_bytes();
        image::Rgb([r, g, b])
    });
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

/// A PNG whose header claims `width` × `height`, with no pixels.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

/// The code, the client error code and the message of a refusal.
fn refusal(status: &Status) -> (Code, ErrorCode, String) {
    let error = error_from_status(status);
    (status.code(), error.code(), error.message)
}

/// The parts of a link url, as the gateway passes them to Download.
fn download_request(url: &str) -> DownloadRequest {
    let (path, query) = url.split_once('?').unwrap();
    let attachment = Uuid::parse_str(path.strip_prefix("/v1/attachments/").unwrap()).unwrap();
    let mut request = DownloadRequest {
        attachment_id: id_bytes(attachment),
        ..DownloadRequest::default()
    };
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap();
        match name {
            "exp" => request.expires_at = value.parse().unwrap(),
            "u" => request.user_id = id_bytes(Uuid::parse_str(value).unwrap()),
            "sig" => value.clone_into(&mut request.signature),
            other => panic!("unexpected {other}"),
        }
    }
    request
}

fn micros(at: chrono::DateTime<Utc>) -> i64 {
    at.timestamp_micros()
}

#[test]
fn a_signature_is_base64url_of_the_hmac_and_verifies_only_unchanged() {
    let keys = keys(1, None);
    let (id, user) = (Uuid::new_v4(), Uuid::new_v4());
    let signature = keys.sign(id, 1_000, user);
    assert_eq!(signature.len(), 43);
    assert!(
        signature
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    );
    assert_eq!(signature, keys.sign(id, 1_000, user));
    assert!(keys.verify(id, 1_000, user, &signature));
    assert!(!keys.verify(id, 1_001, user, &signature));
    assert!(!keys.verify(id, 1_000, Uuid::new_v4(), &signature));
    assert!(!keys.verify(Uuid::new_v4(), 1_000, user, &signature));
    assert!(!keys.verify(id, 1_000, user, "not base64!"));
    assert!(!keys.verify(id, 1_000, user, ""));
    assert_eq!(
        link_path(id, 1_000, user, &signature),
        format!("/v1/attachments/{id}?exp=1000&u={user}&sig={signature}")
    );
}

#[test]
fn the_standby_key_verifies_but_never_signs() {
    let (id, user) = (Uuid::new_v4(), Uuid::new_v4());
    let old = keys(1, None).sign(id, 5, user);
    let rotated = keys(2, Some(1));
    assert!(rotated.verify(id, 5, user, &old));
    assert_ne!(rotated.sign(id, 5, user), old);
    assert_eq!(rotated.sign(id, 5, user), keys(2, None).sign(id, 5, user));
    assert!(!keys(2, None).verify(id, 5, user, &old));
}

#[test]
fn link_keys_are_base64_of_32_bytes_and_a_standby_differs() {
    use base64::Engine as _;
    let short = base64::engine::general_purpose::STANDARD.encode([1u8; 31]);
    assert!(matches!(
        LinkKeys::build(&short, None),
        Err(Rejected::Primary)
    ));
    assert!(matches!(
        LinkKeys::build("not base64!", None),
        Err(Rejected::Primary)
    ));
    assert!(matches!(
        LinkKeys::build(&key(1), Some(&short)),
        Err(Rejected::Secondary)
    ));
    assert!(matches!(
        LinkKeys::build(&key(1), Some(&key(1))),
        Err(Rejected::Secondary)
    ));
    // Surrounding whitespace is not part of the key.
    let padded = format!(" {}\n", key(1));
    let (id, user) = (Uuid::new_v4(), Uuid::new_v4());
    assert_eq!(
        LinkKeys::build(&padded, None).unwrap().sign(id, 1, user),
        keys(1, None).sign(id, 1, user)
    );
    assert!(!format!("{:?}", keys(1, Some(2))).contains(&key(1)));
}

#[test]
fn a_reloaded_link_key_signs_from_the_next_link_on() {
    let directory = std::path::PathBuf::from("target")
        .join(format!("message-link-key-reload-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join("link-key");
    std::fs::write(&file, key(1)).unwrap();
    let reloader = SecretReloader::new(Some(push_credentials::ReloadSettings {
        interval: std::time::Duration::from_secs(30),
        files: [("PUSH_ATTACHMENT_LINK_KEY", file.clone())]
            .into_iter()
            .collect(),
    }));
    let current = reloader
        .watch(("PUSH_ATTACHMENT_LINK_KEY", &key(1)), None, LinkKeys::build)
        .unwrap();
    let (id, user) = (Uuid::new_v4(), Uuid::new_v4());
    let first = current.current().sign(id, 9, user);

    std::fs::write(&file, key(2)).unwrap();
    reloader.poll();
    let rotated = current.current().sign(id, 9, user);
    // A file that is not a key keeps the previous one.
    std::fs::write(&file, "too short").unwrap();
    reloader.poll();
    let kept = current.current().sign(id, 9, user);
    std::fs::remove_dir_all(&directory).unwrap();

    assert_eq!(first, keys(1, None).sign(id, 9, user));
    assert_eq!(rotated, keys(2, None).sign(id, 9, user));
    assert_eq!(kept, rotated);
}

#[tokio::test]
async fn an_uploaded_image_is_sent_and_delivered_with_its_attachment() {
    let world = world();
    let (alice, bob, chat) = world.chat().await;
    let image = png(64, 48);

    let uploaded = world.upload(&alice, &image).await.unwrap();
    let attachment = id(&uploaded.attachment_id).unwrap();
    assert_eq!(attachment.get_version_num(), 4, "ids are random");
    assert_eq!(uploaded.media_type, "image/png");
    assert_eq!(
        uploaded.expires_at,
        micros(world.clock.now() + TimeDelta::hours(24))
    );
    let stored = data(&world.store, AttachmentId(attachment)).await.unwrap();
    assert_eq!(uploaded.size, stored.len() as u64);

    let ack = world
        .send(
            &alice,
            chat,
            "look",
            std::slice::from_ref(&uploaded.attachment_id),
        )
        .await
        .unwrap();
    let entries = world.sync(bob.device).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].message_id, ack.message_id);
    let [delivered] = &entries[0].attachments[..] else {
        panic!("one attachment: {:?}", entries[0].attachments);
    };
    assert_eq!(delivered.attachment_id, uploaded.attachment_id);
    assert_eq!(delivered.media_type, "image/png");
    assert_eq!((delivered.width, delivered.height), (64, 48));
    assert_eq!(delivered.size, stored.len() as u64);
    assert_eq!(&delivered.thumbnail[..4], b"RIFF");
    assert_eq!(&delivered.thumbnail[8..12], b"WEBP");
    assert_eq!(delivered.sha256, Sha256::digest(&stored).to_vec());

    let history = world
        .request(
            &bob,
            request::Body::FetchHistory(FetchHistory {
                conversation_id: id_bytes(chat.0),
                before_seq: None,
                limit: 0,
            }),
        )
        .await
        .unwrap();
    let response::Body::History(page) = history else {
        panic!("not a history page");
    };
    assert_eq!(page.entries[0].attachments, entries[0].attachments);
}

#[tokio::test]
async fn an_edit_of_an_image_message_carries_the_attachments_of_the_message() {
    let world = world();
    let (alice, bob, chat, ack, uploaded) = world.image_message(&png(8, 8)).await;
    let plain = world.send(&alice, chat, "plain", &[]).await.unwrap();
    let change = |target: &SendAck, body: &str| {
        let request = EditRequest {
            user_id: id_bytes(alice.user.0),
            device_id: id_bytes(alice.device.0),
            edit: Some(v1::Edit {
                client_msg_id: id_bytes(ClientMsgId::new().0),
                conversation_id: id_bytes(chat.0),
                target: Some(edit::Target::TargetMessageId(target.message_id.clone())),
                body: body.as_bytes().to_vec(),
                client_ts: None,
            }),
        };
        world.api.edit(Request::new(request))
    };
    change(&ack, "new caption").await.unwrap();
    change(&plain, "plain, edited").await.unwrap();

    let entries = world.sync(bob.device).await;
    let edits: Vec<&Deliver> = entries
        .iter()
        .filter(|entry| entry.kind == i32::from(v1::EntryKind::Edit))
        .collect();
    let [image_edit, plain_edit] = edits[..] else {
        panic!("two edits: {entries:?}");
    };
    assert_eq!(image_edit.target_seq, Some(ack.seq));
    assert_eq!(image_edit.body.as_deref(), Some(b"new caption".as_slice()));
    let [attachment] = &image_edit.attachments[..] else {
        panic!("one attachment: {:?}", image_edit.attachments);
    };
    assert_eq!(attachment.attachment_id, uploaded.attachment_id);
    assert_eq!(
        entries
            .iter()
            .find(|entry| entry.message_id == ack.message_id)
            .unwrap()
            .attachments,
        image_edit.attachments
    );
    assert!(plain_edit.attachments.is_empty());
}

#[tokio::test]
async fn a_send_with_a_malformed_attachment_id_is_invalid() {
    let world = world();
    let (alice, _bob, chat) = world.chat().await;
    let status = world
        .send(&alice, chat, "look", &[vec![1, 2, 3]])
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument);
    assert!(
        error_from_status(&status)
            .message
            .starts_with("attachment_id")
    );
}

#[tokio::test]
async fn svg_and_html_are_refused_whatever_their_declared_type() {
    let world = world();
    let alice = world.person().await;
    for bytes in [
        &br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#[..],
        &b"<!DOCTYPE html><html><body>hi</body></html>"[..],
    ] {
        let status = world.upload(&alice, bytes).await.unwrap_err();
        assert_eq!(
            refusal(&status),
            (
                Code::InvalidArgument,
                ErrorCode::Invalid,
                "unsupported type".to_owned()
            )
        );
    }
}

#[tokio::test]
async fn an_image_over_the_pixel_limit_is_refused() {
    let world = world();
    let alice = world.person().await;
    let status = world
        .upload(&alice, &png_header(7000, 7000))
        .await
        .unwrap_err();
    assert_eq!(
        refusal(&status),
        (
            Code::InvalidArgument,
            ErrorCode::Invalid,
            "too many pixels".to_owned()
        )
    );
    let status = world.upload(&alice, &png_header(10, 10)).await.unwrap_err();
    assert_eq!(refusal(&status).2, "undecodable");
}

#[tokio::test]
async fn an_upload_over_the_size_limit_is_out_of_range() {
    let mut limited = settings(keys(1, None));
    limited.max_bytes = 1_000;
    let world = world_with(Some(limited));
    let alice = world.person().await;
    let too_large = (Code::OutOfRange, ErrorCode::Invalid, "too large".to_owned());

    // Declared too large: refused before any byte.
    let status = world
        .upload_parts(vec![world.start(&alice, Some(1_001))])
        .await
        .unwrap_err();
    assert_eq!(refusal(&status), too_large);
    // Undeclared, and streamed past the limit.
    let status = world
        .upload_parts(vec![
            world.start(&alice, None),
            chunk(&[0; 600]),
            chunk(&[0; 600]),
        ])
        .await
        .unwrap_err();
    assert_eq!(refusal(&status), too_large);
}

#[tokio::test]
async fn an_upload_over_quota_is_resource_exhausted_with_the_wait() {
    let mut limited = settings(keys(1, None));
    limited.quota = Quota {
        uploads_per_hour: 2,
        ..Quota::default()
    };
    let world = world_with(Some(limited));
    let alice = world.person().await;
    let image = png(8, 8);
    world.upload(&alice, &image).await.unwrap();
    world.clock.advance(TimeDelta::minutes(10));
    world.upload(&alice, &image).await.unwrap();

    let status = world.upload(&alice, &image).await.unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted);
    let error = error_from_status(&status);
    assert_eq!(error.code(), ErrorCode::RateLimited);
    assert_eq!(error.retry_after_s, Some(50 * 60));
}

#[tokio::test]
async fn a_third_concurrent_upload_of_a_user_is_rate_limited_until_one_ends() {
    let world = world();
    let (alice, bob) = (world.person().await, world.person().await);
    let image = png(8, 8);
    // Two uploads that started and wait for their bytes.
    let waiting = |person: &Person| {
        let start = futures_util::stream::iter([Ok(world.start(person, None))]);
        world
            .attachments
            .upload_parts(start.chain(futures_util::stream::pending()))
    };
    let mut first = Box::pin(waiting(&alice));
    let mut second = Box::pin(waiting(&alice));
    for upload in [&mut first, &mut second] {
        tokio::time::timeout(std::time::Duration::from_millis(50), upload)
            .await
            .unwrap_err();
    }

    let status = world.upload(&alice, &image).await.unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted);
    let error = error_from_status(&status);
    assert_eq!(error.code(), ErrorCode::RateLimited);
    assert_eq!(error.retry_after_s, Some(1));
    // Another user is not limited by alice's uploads.
    world.upload(&bob, &image).await.unwrap();

    drop(first);
    world.upload(&alice, &image).await.unwrap();
    drop(second);
}

#[tokio::test]
async fn uploads_over_the_process_wide_cap_are_rate_limited_until_one_ends() {
    let mut capped = settings(keys(1, None));
    capped.max_concurrent_uploads = 2;
    let world = world_with(Some(capped));
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let image = png(8, 8);
    let waiting = |person: &Person| {
        let start = futures_util::stream::iter([Ok(world.start(person, None))]);
        world
            .attachments
            .upload_parts(start.chain(futures_util::stream::pending()))
    };
    let mut first = Box::pin(waiting(&alice));
    let mut second = Box::pin(waiting(&bob));
    for upload in [&mut first, &mut second] {
        tokio::time::timeout(std::time::Duration::from_millis(50), upload)
            .await
            .unwrap_err();
    }

    let status = world.upload(&carol, &image).await.unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted);
    let error = error_from_status(&status);
    assert_eq!(error.code(), ErrorCode::RateLimited);
    assert_eq!(error.retry_after_s, Some(1));

    drop(first);
    world.upload(&carol, &image).await.unwrap();
    drop(second);
}

#[test]
fn download_chunks_are_slices_of_the_loaded_bytes() {
    let data = Bytes::from(vec![7u8; 2 * 64 * 1024 + 10]);
    let pieces: Vec<Bytes> = chunks(data.clone()).collect();
    assert_eq!(
        pieces.iter().map(Bytes::len).collect::<Vec<_>>(),
        [64 * 1024, 64 * 1024, 10]
    );
    // No copy: each chunk points into the loaded buffer.
    for (index, piece) in pieces.iter().enumerate() {
        assert_eq!(piece.as_ptr(), data[index * 64 * 1024..].as_ptr());
    }
    assert_eq!(chunks(Bytes::new()).count(), 0);
}

#[test]
fn upload_slots_admit_two_per_user_and_free_on_drop() {
    let slots = UploadSlots::default();
    let (alice, bob) = (UserId::new(), UserId::new());
    let first = slots.try_acquire(alice).unwrap();
    let second = slots.try_acquire(alice).unwrap();
    assert!(slots.try_acquire(alice).is_none());
    let other = slots.try_acquire(bob).unwrap();
    drop(first);
    let third = slots.try_acquire(alice).unwrap();
    drop((second, third, other));
    assert!(slots.is_empty());
}

#[tokio::test]
async fn decodes_run_at_most_their_permits_at_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for permits in [1, 2] {
        let decodes = Decodes::new(permits);
        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let work = (0..6).map(|_| {
            let (running, most) = (Arc::clone(&running), Arc::clone(&most));
            decodes.run(move || {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(30));
                running.fetch_sub(1, Ordering::SeqCst);
            })
        });
        for done in futures_util::future::join_all(work).await {
            done.unwrap();
        }
        assert_eq!(most.load(Ordering::SeqCst), permits);
    }
}

#[tokio::test]
async fn an_upload_must_start_with_who_uploads() {
    let world = world();
    let alice = world.person().await;
    for parts in [
        vec![chunk(&png(8, 8))],
        vec![],
        vec![world.start(&alice, None), world.start(&alice, None)],
    ] {
        let status = world.upload_parts(parts).await.unwrap_err();
        assert_eq!(status.code(), Code::InvalidArgument, "{status:?}");
    }
}

#[tokio::test]
async fn an_upload_checks_the_device_as_identify_does() {
    let world = world();
    let (alice, bob) = (world.person().await, world.person().await);
    let mut parts = vec![world.start(&alice, None), chunk(&png(8, 8))];
    let Some(upload_part::Part::Start(start)) = &mut parts[0].part else {
        unreachable!()
    };
    start.device_id = id_bytes(bob.device.0);
    let status = world.upload_parts(parts).await.unwrap_err();
    assert_eq!(status.code(), Code::PermissionDenied);
    assert_eq!(error_from_status(&status).code(), ErrorCode::UnknownDevice);
}

#[tokio::test]
async fn attachments_disabled_are_not_available_and_not_offered() {
    let world = world_with(None);
    let (alice, bob, chat) = world.chat().await;
    let not_available = |status: &Status| {
        assert_eq!(status.code(), Code::FailedPrecondition, "{status:?}");
        assert_eq!(error_from_status(status).code(), ErrorCode::NotAvailable);
    };

    let status = world.upload(&alice, &png(8, 8)).await.unwrap_err();
    not_available(&status);
    not_available(
        &world
            .send(&alice, chat, "look", &[id_bytes(Uuid::new_v4())])
            .await
            .unwrap_err(),
    );
    let ack = world.send(&alice, chat, "plain", &[]).await.unwrap();
    not_available(
        &world
            .link(&bob, &ack.message_id, &id_bytes(Uuid::new_v4()))
            .await
            .unwrap_err(),
    );
    let request = download_request(&link_path(
        Uuid::new_v4(),
        i64::MAX,
        bob.user.0,
        "signature",
    ));
    not_available(&world.download(request).await.unwrap_err());
}

#[tokio::test]
async fn identify_offers_attachments_only_when_enabled() {
    for enabled in [true, false] {
        let world = if enabled { world() } else { world_with(None) };
        let alice = world.person().await;
        let capabilities = world
            .api
            .identify(Request::new(IdentifyRequest {
                user_id: id_bytes(alice.user.0),
                device_id: id_bytes(alice.device.0),
                issued_at: world.clock.now().timestamp(),
            }))
            .await
            .unwrap()
            .into_inner()
            .capabilities;
        assert_eq!(
            capabilities.contains(&i32::from(Capability::Attachments)),
            enabled
        );
    }
}

#[tokio::test]
async fn a_member_gets_a_link_that_downloads_the_stored_bytes() {
    let world = world();
    // Large enough for several chunks.
    let (_alice, bob, _chat, ack, uploaded) = world.image_message(&png(200, 200)).await;
    let link = world
        .link(&bob, &ack.message_id, &uploaded.attachment_id)
        .await
        .unwrap();
    let expires = micros(world.clock.now() + TimeDelta::seconds(300));
    assert_eq!(link.expires_at, expires);
    let attachment = id(&uploaded.attachment_id).unwrap();
    assert!(
        link.url.starts_with(&format!(
            "/v1/attachments/{attachment}?exp={expires}&u={}&sig=",
            bob.user.0
        )),
        "{}",
        link.url
    );

    let (head, bytes) = world.download(download_request(&link.url)).await.unwrap();
    let stored = data(&world.store, AttachmentId(attachment)).await.unwrap();
    assert!(stored.len() > 64 * 1024);
    assert_eq!(bytes, stored);
    assert_eq!(head.media_type, "image/png");
    assert_eq!(head.size, stored.len() as u64);
    assert_eq!(head.link_expires_at, expires);
}

#[tokio::test]
async fn owner_attachment_links_bind_the_scope_and_download_as_the_agent() {
    let world = world();
    let owner = world.person().await;
    let agent = UserId::new();
    world.svc.enroll_agent(owner.user, agent).await.unwrap();
    world
        .svc
        .set_agent_policy(owner.user, agent, push_domain::AgentPolicy::AutoAny)
        .await
        .unwrap();
    let sender = world.person().await;
    world.svc.contact_request(sender.user, agent).await.unwrap();
    let chat = world.svc.open_direct(sender.user, agent).await.unwrap();
    let uploaded = world.upload(&sender, &png(8, 8)).await.unwrap();
    let ack = world
        .send(
            &sender,
            chat,
            "private caption",
            std::slice::from_ref(&uploaded.attachment_id),
        )
        .await
        .unwrap();
    let owners =
        AgentOwnersApi::new(Arc::clone(&world.svc)).with_attachments(settings(keys(1, None)));
    let request = AgentAttachmentLinkRequest {
        agent: Some(AgentRef {
            owner_user_id: id_bytes(owner.user.0),
            agent_user_id: id_bytes(agent.0),
        }),
        conversation_id: id_bytes(chat.0),
        message_id: ack.message_id.clone(),
        attachment_id: uploaded.attachment_id.clone(),
    };
    let link = owners
        .attachment_link(Request::new(request.clone()))
        .await
        .unwrap()
        .into_inner();
    let signed = download_request(&link.url);
    assert_eq!(signed.user_id, id_bytes(agent.0));
    let (_, bytes) = world.download(signed).await.unwrap();
    assert_eq!(
        error_from_status(
            &world
                .link(&owner, &ack.message_id, &uploaded.attachment_id)
                .await
                .unwrap_err()
        )
        .code(),
        ErrorCode::NotMember
    );
    let stored = data(
        &world.store,
        AttachmentId(id(&uploaded.attachment_id).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(bytes, stored);

    let history = AgentHistoryRequest {
        agent: request.agent.clone(),
        conversation_id: request.conversation_id.clone(),
        before_seq: None,
        limit: 50,
    };
    let page = owners
        .history(Request::new(history.clone()))
        .await
        .unwrap()
        .into_inner();
    let entry = page
        .entries
        .iter()
        .find(|entry| entry.message_id == ack.message_id)
        .unwrap();
    assert_eq!(entry.attachments.len(), 1);
    assert_eq!(entry.attachments[0].attachment_id, uploaded.attachment_id);
    assert_eq!(entry.body.as_deref(), Some(b"private caption".as_slice()));

    let stranger = world.person().await;
    let other_agent = UserId::new();
    world
        .svc
        .enroll_agent(stranger.user, other_agent)
        .await
        .unwrap();
    let same_owner_agent = UserId::new();
    world
        .svc
        .enroll_agent(owner.user, same_owner_agent)
        .await
        .unwrap();
    let other_chat = world
        .svc
        .open_direct(owner.user, same_owner_agent)
        .await
        .unwrap();
    let other_upload = world.upload(&owner, &png(9, 9)).await.unwrap();
    let other_ack = world
        .send(
            &owner,
            other_chat,
            "",
            std::slice::from_ref(&other_upload.attachment_id),
        )
        .await
        .unwrap();
    let unclaimed = world.upload(&owner, &png(10, 10)).await.unwrap();
    let mut invalid = Vec::new();
    for (caller, target) in [
        (stranger.user, agent),
        (stranger.user, other_agent),
        (owner.user, same_owner_agent),
    ] {
        let mut bad = request.clone();
        bad.agent = Some(AgentRef {
            owner_user_id: id_bytes(caller.0),
            agent_user_id: id_bytes(target.0),
        });
        invalid.push(bad);
    }
    let mut bad = request.clone();
    bad.conversation_id = id_bytes(other_chat.0);
    invalid.push(bad);
    let mut bad = request.clone();
    bad.message_id = other_ack.message_id;
    invalid.push(bad);
    for attachment in [
        other_upload.attachment_id,
        unclaimed.attachment_id,
        id_bytes(Uuid::new_v4()),
    ] {
        let mut bad = request.clone();
        bad.attachment_id = attachment;
        invalid.push(bad);
    }
    for bad in invalid {
        let status = owners.attachment_link(Request::new(bad)).await.unwrap_err();
        assert!(matches!(
            error_from_status(&status).code(),
            ErrorCode::UserNotFound | ErrorCode::NotMember | ErrorCode::TargetNotFound
        ));
    }
    let mut forged = download_request(&link.url);
    forged.user_id = id_bytes(stranger.user.0);
    assert_eq!(
        world.download(forged).await.unwrap_err().code(),
        Code::PermissionDenied
    );
    let mut forged = download_request(&link.url);
    forged.signature = forged
        .signature
        .replace(&owner.user.0.to_string(), &stranger.user.0.to_string());
    assert_eq!(
        world.download(forged).await.unwrap_err().code(),
        Code::PermissionDenied
    );
    let mut stripped = download_request(&link.url);
    stripped.signature = stripped.signature.rsplit('.').next().unwrap().to_owned();
    assert_eq!(
        world.download(stripped).await.unwrap_err().code(),
        Code::PermissionDenied
    );

    world
        .svc
        .delete_message(push_domain::DeleteMessage {
            sender: sender.user,
            device: sender.device,
            conversation: chat,
            client_msg_id: ClientMsgId::new(),
            target: push_domain::MessageRef::Id(push_domain::MessageId(
                id(&ack.message_id).unwrap(),
            )),
        })
        .await
        .unwrap();
    let page = owners
        .history(Request::new(history))
        .await
        .unwrap()
        .into_inner();
    let deleted = page
        .entries
        .iter()
        .find(|entry| entry.message_id == ack.message_id)
        .unwrap();
    assert!(deleted.deleted);
    assert!(deleted.attachments.is_empty());
    assert!(deleted.body.is_none());
    assert_eq!(
        owners
            .attachment_link(Request::new(request))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );
    assert_eq!(
        world
            .download(download_request(&link.url))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );
}

#[tokio::test]
async fn owner_attachment_links_and_signed_downloads_obey_the_agents_history_window() {
    let world = world();
    let owner = world.person().await;
    let agent = UserId::new();
    world.svc.enroll_agent(owner.user, agent).await.unwrap();
    let group = world
        .svc
        .create_group(owner.user, "images", &[agent])
        .await
        .unwrap();
    let owners =
        AgentOwnersApi::new(Arc::clone(&world.svc)).with_attachments(settings(keys(1, None)));
    let request = |message: &SendAck, upload: &UploadReply| AgentAttachmentLinkRequest {
        agent: Some(AgentRef {
            owner_user_id: id_bytes(owner.user.0),
            agent_user_id: id_bytes(agent.0),
        }),
        conversation_id: id_bytes(group.0),
        message_id: message.message_id.clone(),
        attachment_id: upload.attachment_id.clone(),
    };
    let upload = world.upload(&owner, &png(8, 8)).await.unwrap();
    let before = world
        .send(
            &owner,
            group,
            "",
            std::slice::from_ref(&upload.attachment_id),
        )
        .await
        .unwrap();
    let old_request = request(&before, &upload);
    let link = owners
        .attachment_link(Request::new(old_request.clone()))
        .await
        .unwrap()
        .into_inner();
    world
        .svc
        .remove_member(owner.user, group, agent)
        .await
        .unwrap();
    assert!(world.download(download_request(&link.url)).await.is_ok());

    let upload = world.upload(&owner, &png(9, 9)).await.unwrap();
    let after = world
        .send(
            &owner,
            group,
            "",
            std::slice::from_ref(&upload.attachment_id),
        )
        .await
        .unwrap();
    assert_eq!(
        owners
            .attachment_link(Request::new(request(&after, &upload)))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );
    let expires = micros(world.clock.now() + TimeDelta::seconds(60));
    let attachment = id(&upload.attachment_id).unwrap();
    let signature = keys(1, None).sign(attachment, expires, agent.0);
    let invisible = link_path(attachment, expires, agent.0, &signature);
    assert_eq!(
        world
            .download(download_request(&invisible))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );

    world
        .svc
        .add_members(owner.user, group, &[agent])
        .await
        .unwrap();
    assert_eq!(
        owners
            .attachment_link(Request::new(old_request))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );
    assert_eq!(
        world
            .download(download_request(&link.url))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );
}

#[tokio::test]
async fn owner_attachment_downloads_stop_when_either_principal_is_deleted() {
    for delete_owner in [false, true] {
        let world = world();
        let owner = world.person().await;
        let agent = UserId::new();
        world.svc.enroll_agent(owner.user, agent).await.unwrap();
        let chat = world.svc.open_direct(owner.user, agent).await.unwrap();
        let upload = world.upload(&owner, &png(8, 8)).await.unwrap();
        let ack = world
            .send(
                &owner,
                chat,
                "",
                std::slice::from_ref(&upload.attachment_id),
            )
            .await
            .unwrap();
        let owners =
            AgentOwnersApi::new(Arc::clone(&world.svc)).with_attachments(settings(keys(1, None)));
        let request = AgentAttachmentLinkRequest {
            agent: Some(AgentRef {
                owner_user_id: id_bytes(owner.user.0),
                agent_user_id: id_bytes(agent.0),
            }),
            conversation_id: id_bytes(chat.0),
            message_id: ack.message_id,
            attachment_id: upload.attachment_id,
        };
        let link = owners
            .attachment_link(Request::new(request.clone()))
            .await
            .unwrap()
            .into_inner();
        world
            .svc
            .user_deleted(if delete_owner { owner.user } else { agent })
            .await
            .unwrap();
        assert_eq!(
            owners
                .attachment_link(Request::new(request))
                .await
                .unwrap_err()
                .code(),
            Code::NotFound
        );
        assert_eq!(
            world
                .download(download_request(&link.url))
                .await
                .unwrap_err()
                .code(),
            Code::NotFound
        );
    }
}

#[test]
fn owner_link_signatures_are_distinct_from_member_links_and_rotate_with_the_keys() {
    let (attachment, agent, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let signature = keys(1, None).sign_owner(attachment, 123, agent, owner);
    let mac = signature.rsplit('.').next().unwrap();
    assert!(keys(1, None).verify_owner(attachment, 123, agent, owner, mac));
    assert!(keys(2, Some(1)).verify_owner(attachment, 123, agent, owner, mac));
    assert!(!keys(2, None).verify_owner(attachment, 123, agent, owner, mac));
    assert!(!keys(1, None).verify(attachment, 123, agent, mac));
    for (attachment, expires, agent, owner) in [
        (Uuid::new_v4(), 123, agent, owner),
        (attachment, 124, agent, owner),
        (attachment, 123, Uuid::new_v4(), owner),
        (attachment, 123, agent, Uuid::new_v4()),
    ] {
        assert!(!keys(1, None).verify_owner(attachment, expires, agent, owner, mac));
    }
}

#[tokio::test]
async fn links_are_only_for_members_and_live_messages() {
    let world = world();
    let (alice, bob, chat, ack, uploaded) = world.image_message(&png(8, 8)).await;
    let carol = world.person().await;

    let status = world
        .link(&carol, &ack.message_id, &uploaded.attachment_id)
        .await
        .unwrap_err();
    assert_eq!(error_from_status(&status).code(), ErrorCode::NotMember);
    let status = world
        .link(&bob, &ack.message_id, &id_bytes(Uuid::new_v4()))
        .await
        .unwrap_err();
    assert_eq!(error_from_status(&status).code(), ErrorCode::TargetNotFound);
    let status = world
        .link(&bob, &ack.message_id, &[1, 2])
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument);

    world
        .api
        .delete(Request::new(DeleteRequest {
            user_id: id_bytes(alice.user.0),
            device_id: id_bytes(alice.device.0),
            delete: Some(v1::Delete {
                client_msg_id: id_bytes(ClientMsgId::new().0),
                conversation_id: id_bytes(chat.0),
                target: Some(delete::Target::TargetMessageId(ack.message_id.clone())),
            }),
        }))
        .await
        .unwrap();
    let status = world
        .link(&bob, &ack.message_id, &uploaded.attachment_id)
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::NotFound);
    assert_eq!(error_from_status(&status).code(), ErrorCode::TargetNotFound);
}

#[tokio::test]
async fn a_link_signed_with_the_previous_key_still_downloads_during_the_overlap() {
    let world = world_with(Some(settings(keys(2, Some(1)))));
    let (_alice, bob, _chat, _ack, uploaded) = world.image_message(&png(8, 8)).await;
    let attachment = id(&uploaded.attachment_id).unwrap();
    let expires = micros(world.clock.now() + TimeDelta::seconds(60));
    let old = keys(1, None).sign(attachment, expires, bob.user.0);
    let request = download_request(&link_path(attachment, expires, bob.user.0, &old));
    assert!(world.download(request).await.is_ok());

    let unknown = keys(3, None).sign(attachment, expires, bob.user.0);
    let request = download_request(&link_path(attachment, expires, bob.user.0, &unknown));
    let status = world.download(request).await.unwrap_err();
    assert_eq!(status.code(), Code::PermissionDenied);
}

#[tokio::test]
async fn a_bad_or_expired_link_is_permission_denied() {
    let world = world();
    let (alice, bob, _chat, ack, uploaded) = world.image_message(&png(8, 8)).await;
    let link = world
        .link(&bob, &ack.message_id, &uploaded.attachment_id)
        .await
        .unwrap();

    // Another user's name on bob's link.
    let mut stolen = download_request(&link.url);
    stolen.user_id = id_bytes(alice.user.0);
    let status = world.download(stolen).await.unwrap_err();
    assert_eq!(status.code(), Code::PermissionDenied);
    let mut extended = download_request(&link.url);
    extended.expires_at += 1;
    assert_eq!(
        world.download(extended).await.unwrap_err().code(),
        Code::PermissionDenied
    );

    world.clock.advance(TimeDelta::seconds(300));
    let status = world
        .download(download_request(&link.url))
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::PermissionDenied);
}

#[tokio::test]
async fn a_link_to_a_deleted_message_is_not_found() {
    let world = world();
    let (alice, bob, chat, ack, uploaded) = world.image_message(&png(8, 8)).await;
    let link = world
        .link(&bob, &ack.message_id, &uploaded.attachment_id)
        .await
        .unwrap();
    world
        .svc
        .delete_message(push_domain::DeleteMessage {
            sender: alice.user,
            device: alice.device,
            conversation: chat,
            client_msg_id: ClientMsgId::new(),
            target: push_domain::MessageRef::Id(push_domain::MessageId(
                id(&ack.message_id).unwrap(),
            )),
        })
        .await
        .unwrap();
    let status = world
        .download(download_request(&link.url))
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::NotFound);
}

#[tokio::test]
async fn expired_and_collected_uploads_can_be_replaced_without_changing_client_id() {
    for collected in [false, true] {
        let world = world();
        let (alice, _bob, chat) = world.chat().await;
        let uploaded = world.upload(&alice, &png(8, 8)).await.unwrap();
        let client_id = ClientMsgId::new();
        let request = |attachment_id| SendRequest {
            user_id: id_bytes(alice.user.0),
            device_id: id_bytes(alice.device.0),
            send: Some(v1::Send {
                client_msg_id: id_bytes(client_id.0),
                conversation_id: id_bytes(chat.0),
                content_type: ContentType::Text.into(),
                body: b"same message".to_vec(),
                attachments: vec![AttachmentRef { attachment_id }],
                ..Default::default()
            }),
        };
        world.clock.advance(TimeDelta::hours(25));
        if collected {
            assert_eq!(
                collect_garbage(world.svc.as_ref()).await.unwrap().uploads,
                1
            );
        }
        let status = world
            .api
            .send(Request::new(request(uploaded.attachment_id)))
            .await
            .unwrap_err();
        let error = error_from_status(&status);
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(error.code(), ErrorCode::AttachmentExpired);
        assert_eq!(
            error.message,
            if collected {
                "invalid input: unknown attachment"
            } else {
                "invalid input: expired"
            }
        );
        assert!(!error.retryable);
        let replacement = world.upload(&alice, &png(8, 8)).await.unwrap();
        let send = request(replacement.attachment_id);
        let first = world
            .api
            .send(Request::new(send.clone()))
            .await
            .unwrap()
            .into_inner();
        let retry = world
            .api
            .send(Request::new(send))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(first, retry);
        assert_eq!(first.client_msg_id, id_bytes(client_id.0));
    }
}

#[tokio::test]
async fn garbage_collection_deletes_expired_uploads() {
    let world = world();
    let alice = world.person().await;
    let uploaded = world.upload(&alice, &png(8, 8)).await.unwrap();
    let attachment = AttachmentId(id(&uploaded.attachment_id).unwrap());

    let report = collect_garbage(world.svc.as_ref()).await.unwrap();
    assert_eq!(report.uploads, 0);
    world.clock.advance(TimeDelta::hours(25));
    let report = collect_garbage(world.svc.as_ref()).await.unwrap();
    assert_eq!(report.uploads, 1);
    assert_eq!(world.store.get(attachment).await, Ok(None));
}

#[tokio::test]
async fn an_owner_tombstone_revokes_links_to_third_party_uploads_before_agent_deletion() {
    let world = world();
    let owner = world.person().await;
    let sender = world.person().await;
    let agent = UserId::new();
    world.svc.enroll_agent(owner.user, agent).await.unwrap();
    world
        .svc
        .set_agent_policy(owner.user, agent, push_domain::AgentPolicy::AutoAny)
        .await
        .unwrap();
    world.svc.contact_request(sender.user, agent).await.unwrap();
    let chat = world.svc.open_direct(sender.user, agent).await.unwrap();
    let upload = world.upload(&sender, &png(8, 8)).await.unwrap();
    let attachment = AttachmentId(id(&upload.attachment_id).unwrap());
    let ack = world
        .send(
            &sender,
            chat,
            "third-party caption",
            std::slice::from_ref(&upload.attachment_id),
        )
        .await
        .unwrap();
    let owners =
        AgentOwnersApi::new(Arc::clone(&world.svc)).with_attachments(settings(keys(1, None)));
    let request = AgentAttachmentLinkRequest {
        agent: Some(AgentRef {
            owner_user_id: id_bytes(owner.user.0),
            agent_user_id: id_bytes(agent.0),
        }),
        conversation_id: id_bytes(chat.0),
        message_id: ack.message_id,
        attachment_id: upload.attachment_id,
    };
    let link = owners
        .attachment_link(Request::new(request.clone()))
        .await
        .unwrap()
        .into_inner();
    assert!(world.download(download_request(&link.url)).await.is_ok());

    world.svc.user_deleted(owner.user).await.unwrap();
    assert!(data(&world.store, attachment).await.is_some());
    let history = world.svc.history(agent, chat, None, 50).await.unwrap();
    assert_eq!(history.entries.len(), 1);
    assert_eq!(
        history.entries[0].body.as_deref(),
        Some(b"third-party caption".as_slice())
    );
    assert!(
        world
            .svc
            .download_target(attachment, agent)
            .await
            .unwrap()
            .is_some()
    );

    let issued = owners.attachment_link(Request::new(request)).await;
    let downloaded = world.download(download_request(&link.url)).await;
    assert_eq!(
        (
            issued.err().map(|status| status.code()),
            downloaded.err().map(|status| status.code())
        ),
        (Some(Code::NotFound), Some(Code::NotFound)),
        "owner revocation must not depend on the agent-deletion event or upload cleanup"
    );
}
