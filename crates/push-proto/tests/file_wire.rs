//! The additive wire fields of file attachments round-trip, and old bytes still decode.

use prost::Message;
use push_proto::internal::v1::UploadStart;
use push_proto::v1::{
    AgentSettings, Attachment, AttachmentKind, Capability, ErrorCode, InboundPolicy, Ready,
    ScanState, frame::Body,
};
use push_proto::{decode_frame, encode_frame};

#[test]
fn a_file_attachment_keeps_its_kind_name_and_scan_state() {
    let attachment = Attachment {
        kind: AttachmentKind::File.into(),
        file_name: "report.pdf".into(),
        scan_state: ScanState::Pending.into(),
        size: 2_400_000,
        ..Attachment::default()
    };
    let back = Attachment::decode(attachment.encode_to_vec().as_slice()).unwrap();
    assert_eq!(back.kind(), AttachmentKind::File);
    assert_eq!(back.file_name, "report.pdf");
    assert_eq!(back.scan_state(), ScanState::Pending);
}

#[test]
fn an_old_attachment_decodes_with_an_unspecified_kind() {
    // Fields 1-7 only: attachment_id and size.
    let old = [0x0A, 0x01, 0x07, 0x18, 0x05];
    let attachment = Attachment::decode(old.as_slice()).unwrap();
    assert_eq!(attachment.kind(), AttachmentKind::Unspecified);
    assert_eq!(attachment.scan_state(), ScanState::Unspecified);
    assert!(attachment.file_name.is_empty());
}

#[test]
fn ready_carries_the_file_limits_and_the_capability() {
    let ready = Ready {
        capabilities: vec![Capability::FileAttachments.into()],
        attachment_max_file_bytes: 25 << 20,
        attachment_quota_remaining: Some(0),
        ..Ready::default()
    };
    let Ok(Body::Ready(back)) = decode_frame(&encode_frame(Body::Ready(ready))) else {
        panic!("not a Ready");
    };
    assert_eq!(back.capabilities, [Capability::FileAttachments as i32]);
    assert_eq!(back.attachment_max_file_bytes, 25 << 20);
    assert_eq!(back.attachment_quota_remaining, Some(0));
    assert_eq!(Ready::default().attachment_quota_remaining, None);
}

#[test]
fn the_new_numbers_are_the_planned_ones() {
    assert_eq!(Capability::FileAttachments as i32, 5);
    assert_eq!(ErrorCode::AttachmentBlocked as i32, 38);
    assert_eq!(ErrorCode::ScanPending as i32, 39);
    assert_eq!(ErrorCode::DownloadMethodOff as i32, 40);
    let settings = AgentSettings {
        files: InboundPolicy::Contacts.into(),
        ..AgentSettings::default()
    };
    assert_eq!(settings.encode_to_vec(), [0x30, 0x03]);
}

#[test]
fn an_upload_start_carries_the_file_fields() {
    let start = UploadStart {
        kind: AttachmentKind::File.into(),
        file_name: "a.zip".into(),
        content_sha256: vec![7; 32],
        declared_size: 99,
        ..UploadStart::default()
    };
    let back = UploadStart::decode(start.encode_to_vec().as_slice()).unwrap();
    assert_eq!(back.kind(), AttachmentKind::File);
    assert_eq!((back.file_name.as_str(), back.declared_size), ("a.zip", 99));
    assert_eq!(back.content_sha256, vec![7; 32]);
}
