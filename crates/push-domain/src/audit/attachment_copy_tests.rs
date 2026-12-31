//! What the `message.sent` record keeps of an attachment's bytes: only the SHA-256 and the
//! metadata in `hash` mode, and with `bytes` the name of the archive object whose copy is
//! queued in the same transaction.

use chrono::Utc;
use push_audit::record::chat::{
    Attachment as RecordAttachment, AttachmentKind as RecordAttachmentKind, AttachmentProof,
    ScanState as RecordScan,
};
use push_audit::record::{AuditRecord, Body, Payload, RecordKind};
use push_audit::{AttachmentMode, AuditConfig, EventFamily, Hash};

use super::{AuditSettings, AuditTx};
use crate::attachments::files::{
    AttachmentFileStore, AttachmentKind, FileMeta, FileUpload, ScanState, StorageQuota,
};
use crate::attachments::{Attachment, AttachmentStore, BlobRecord, Quota};
use crate::ids::{AttachmentId, ClientMsgId, DeviceId};
use crate::model::ContentType;
use crate::send::SendMessage;
use crate::store::{Store, Tx};
use crate::testing::{TestService, befriend, service, user};

const SHA256: [u8; 32] = [7; 32];

pub(crate) fn config(mode: AttachmentMode) -> AuditConfig {
    AuditConfig {
        enabled: true,
        include: vec![EventFamily::Messages, EventFamily::Attachments],
        attachments: mode,
        ..AuditConfig::default()
    }
}

pub(crate) fn encrypted(id: AttachmentId) -> BlobRecord {
    BlobRecord {
        backend: "object-store".into(),
        object_id: id,
        envelope: Some("wrapped".into()),
    }
}

/// Sends a message with one attachment stored as `record(id)`, and returns the attachment
/// and the record of the send.
async fn sent(
    mode: AttachmentMode,
    record: fn(AttachmentId) -> BlobRecord,
) -> (TestService, AttachmentId, AuditRecord) {
    sent_as(mode, record, FileMeta::default()).await
}

/// The same, for an attachment with the file side `file`.
pub(crate) async fn sent_as(
    mode: AttachmentMode,
    record: fn(AttachmentId) -> BlobRecord,
    file: FileMeta,
) -> (TestService, AttachmentId, AuditRecord) {
    sent_with(config(mode), record, file).await
}

/// The same, under the audit settings udit.
pub(crate) async fn sent_with(
    audit: AuditConfig,
    record: fn(AttachmentId) -> BlobRecord,
    file: FileMeta,
) -> (TestService, AttachmentId, AuditRecord) {
    let svc: TestService = service()
        .0
        .with_attachments(true)
        .with_max_files_per_message(1)
        .with_audit(AuditSettings::new(audit));
    let (alice, bob) = (user(&svc).await, user(&svc).await);
    befriend(&svc, alice, bob).await;
    let conversation = svc.open_direct(alice, bob).await.unwrap();
    let device = DeviceId::new();
    svc.register_device(device, alice).await.unwrap();
    let now = Utc::now();
    let media_type = match file.kind {
        AttachmentKind::Image => "image/png",
        AttachmentKind::File => "application/gzip",
    };
    let attachment = Attachment {
        id: AttachmentId::new(),
        uploader: alice,
        conversation: None,
        message: None,
        ordinal: 0,
        media_type: media_type.into(),
        size: 3,
        width: 640,
        height: 480,
        sha256: SHA256.to_vec(),
        thumbnail: b"thumb".to_vec(),
        created_at: now,
        claimed_at: None,
        file: file.clone(),
    };
    let quota = Quota {
        uploads_per_hour: 100,
        bytes_per_day: 1 << 30,
    };
    svc.store.reserve_blob(attachment.id).await.unwrap();
    let upload = FileUpload {
        attachment: attachment.clone(),
        blob: record(attachment.id),
        meta: file,
        storage: StorageQuota::default(),
        max_file_bytes: 0,
        session: None,
    };
    svc.store.put_file(upload, &quota, 3, now).await.unwrap();
    let message = SendMessage {
        sender: alice,
        device,
        conversation,
        client_msg_id: ClientMsgId::new(),
        content_type: ContentType::Text,
        body: b"look".to_vec(),
        client_ts: None,
        attachments: vec![attachment.id],
        files_allowed: true,
        correlation: None,
        approvals_off: None,
    };
    svc.send_message(message).await.unwrap();
    let mut tx = svc.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 100).await.unwrap();
    tx.rollback().await.unwrap();
    let sent = rows
        .into_iter()
        .map(|row| row.record)
        .find(|record| record.body.kind() == RecordKind::MessageSent)
        .unwrap();
    (svc, attachment.id, sent)
}

fn proof(record: &AuditRecord) -> AttachmentProof {
    let Body::Plain(Payload::MessageSent(sent)) = &record.body else {
        panic!("not a plain message.sent");
    };
    sent.attachments[0].proof.clone()
}

async fn copy_queued(svc: &TestService, attachment: AttachmentId) -> bool {
    let mut tx = svc.store.begin().await.unwrap();
    let queued = tx.finish_attachment_copy(attachment).await.unwrap();
    tx.rollback().await.unwrap();
    queued
}

#[tokio::test]
async fn bytes_mode_names_the_archive_object_and_queues_its_copy() {
    let (svc, id, record) = sent(AttachmentMode::Bytes, encrypted).await;

    let day = record.occurred_at.day();
    assert_eq!(
        proof(&record),
        AttachmentProof::Bytes {
            sha256: Hash(SHA256),
            object: format!("attachments/{day}/{}", id.0),
        }
    );
    assert!(copy_queued(&svc, id).await);
}

#[tokio::test]
async fn hash_mode_keeps_the_sha256_and_the_metadata_only() {
    let (svc, id, record) = sent(AttachmentMode::Hash, encrypted).await;

    assert_eq!(proof(&record), AttachmentProof::Hash(Hash(SHA256)));
    assert!(!copy_queued(&svc, id).await, "hash mode queues no copy");
}

#[tokio::test]
async fn metadata_mode_keeps_neither_a_hash_nor_a_copy() {
    let (svc, id, record) = sent(AttachmentMode::Metadata, encrypted).await;

    assert_eq!(proof(&record), AttachmentProof::Metadata);
    assert!(!copy_queued(&svc, id).await);
}

#[tokio::test]
async fn bytes_mode_falls_back_to_the_hash_for_bytes_kept_in_the_database() {
    let (svc, id, record) = sent(AttachmentMode::Bytes, BlobRecord::postgres).await;

    assert_eq!(proof(&record), AttachmentProof::Hash(Hash(SHA256)));
    assert!(!copy_queued(&svc, id).await);
}

fn clean_file() -> FileMeta {
    FileMeta {
        kind: AttachmentKind::File,
        file_name: "report.tar.gz".into(),
        scan_state: ScanState::Clean,
        upload_sha256: None,
    }
}

fn listed(record: &AuditRecord) -> RecordAttachment {
    let Body::Plain(Payload::MessageSent(sent)) = &record.body else {
        panic!("not a plain message.sent");
    };
    sent.attachments[0].clone()
}

#[tokio::test]
async fn a_file_record_names_the_file_and_says_it_is_one() {
    let (_, _, record) = sent_as(AttachmentMode::Hash, encrypted, clean_file()).await;

    let file = listed(&record);
    assert_eq!(file.name, "report.tar.gz");
    assert_eq!(file.kind, RecordAttachmentKind::File);
    assert_eq!(file.scan_state, RecordScan::Clean);
    assert_eq!(file.content_type, "application/gzip");
    assert_eq!(file.proof, AttachmentProof::Hash(Hash(SHA256)));
}

#[tokio::test]
async fn an_image_record_stays_an_unnamed_image() {
    let (_, _, record) = sent(AttachmentMode::Hash, encrypted).await;

    let image = listed(&record);
    assert_eq!(image.kind, RecordAttachmentKind::Image);
    assert_eq!(image.scan_state, RecordScan::None);
    assert_eq!(image.name, "");
}

#[tokio::test]
async fn metadata_mode_drops_the_hash_of_a_file_and_keeps_its_name() {
    let (svc, id, record) = sent_as(AttachmentMode::Metadata, encrypted, clean_file()).await;

    let file = listed(&record);
    assert_eq!(file.proof, AttachmentProof::Metadata);
    assert_eq!(file.name, "report.tar.gz");
    assert!(!copy_queued(&svc, id).await);
}

#[tokio::test]
async fn bytes_mode_queues_the_copy_of_a_file() {
    let (svc, id, record) = sent_as(AttachmentMode::Bytes, encrypted, clean_file()).await;

    let day = record.occurred_at.day();
    assert_eq!(
        listed(&record).proof,
        AttachmentProof::Bytes {
            sha256: Hash(SHA256),
            object: format!("attachments/{day}/{}", id.0),
        }
    );
    assert!(copy_queued(&svc, id).await);
}

async fn accessed_records(svc: &TestService) -> Vec<AuditRecord> {
    let mut tx = svc.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 100).await.unwrap();
    tx.rollback().await.unwrap();
    let accessed = |record: &AuditRecord| record.body.kind() == RecordKind::AttachmentAccessed;
    rows.into_iter()
        .map(|row| row.record)
        .filter(accessed)
        .collect()
}

#[tokio::test]
async fn a_download_queues_who_read_which_attachment_of_which_message() {
    let (svc, id, _) = sent(AttachmentMode::Hash, encrypted).await;
    let attachment = svc.store.get(id).await.unwrap().unwrap();

    svc.record_attachment_access(attachment.uploader, &attachment)
        .await
        .unwrap();

    let [record] = accessed_records(&svc).await.try_into().unwrap();
    assert_eq!(record.actor.id, attachment.uploader.0);
    assert_eq!(record.conversation_id, attachment.conversation.map(|c| c.0));
    let Body::Plain(Payload::AttachmentAccessed(accessed)) = record.body else {
        panic!("not a plain attachment.accessed");
    };
    assert_eq!(accessed.attachment_id, id.0);
    assert_eq!(Some(accessed.message_id), attachment.message.map(|m| m.0));
}

#[tokio::test]
async fn an_unclaimed_attachment_is_not_a_message_and_records_nothing() {
    let (svc, id, _) = sent(AttachmentMode::Hash, encrypted).await;
    let mut attachment = svc.store.get(id).await.unwrap().unwrap();
    attachment.message = None;

    svc.record_attachment_access(attachment.uploader, &attachment)
        .await
        .unwrap();

    assert!(accessed_records(&svc).await.is_empty());
}
