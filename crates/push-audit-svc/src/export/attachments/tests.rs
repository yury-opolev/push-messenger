use push_audit::record::chat::{
    AttachmentKind, AttachmentStored, ContentType, MessageSent, ScanState,
};
use push_audit::record::{Actor, AuditRecord, Timestamp};
use push_audit::{ChainWriter, Segment};

use super::*;

fn attachment(number: u128, proof: AttachmentProof) -> Attachment {
    Attachment {
        attachment_id: Uuid::from_u128(number),
        name: format!("file-{number}.pdf"),
        content_type: "application/pdf".into(),
        size: 10 * u64::try_from(number).unwrap(),
        proof,
        kind: AttachmentKind::File,
        scan_state: ScanState::None,
    }
}

fn line(payload: Payload) -> (Uuid, String) {
    let record = AuditRecord {
        id: Uuid::now_v7(),
        occurred_at: Timestamp(chrono::Utc::now()),
        client_ts: None,
        actor: Actor::person(Uuid::from_u128(1)),
        conversation_id: None,
        members_at_time: None,
        correlation: None,
        config_version: "0".repeat(64),
        policy_version: None,
        body: Body::Plain(payload),
    };
    let id = record.id;
    let segment = Segment {
        day: "2026-12-20".parse().unwrap(),
        shard: 0,
    };
    let mut writer = ChainWriter::new(segment, Hash::ZERO);
    let chained = writer
        .append(record, Timestamp(chrono::Utc::now()))
        .unwrap();
    (id, chained.text)
}

fn sent(attachments: Vec<Attachment>) -> Payload {
    Payload::MessageSent(MessageSent {
        message_id: Uuid::from_u128(9),
        client_msg_id: None,
        content_type: ContentType::Text,
        body: None,
        answer: None,
        attachments,
    })
}

#[test]
fn a_message_lists_each_attachment_with_what_the_trail_keeps() {
    let hash = Hash::of(&[b"bytes"]);
    let proofs = [
        AttachmentProof::Metadata,
        AttachmentProof::Hash(hash),
        AttachmentProof::Bytes {
            sha256: hash,
            object: "days/0/2026-12-20/blob".into(),
        },
    ];
    let attachments: Vec<_> = proofs
        .into_iter()
        .zip(1..)
        .map(|(proof, number)| attachment(number, proof))
        .collect();
    let (id, text) = line(sent(attachments));

    let found = entries(&text);

    assert_eq!(found.len(), 3);
    assert!(found.iter().all(|entry| entry.record_id == id));
    assert_eq!((found[0].sha256, found[0].object.clone()), (None, None));
    assert_eq!(
        (found[1].sha256, found[1].object.clone()),
        (Some(hash), None)
    );
    assert_eq!(found[2].object.as_deref(), Some("days/0/2026-12-20/blob"));
    assert_eq!(found[2].name, "file-3.pdf");
    assert!(found.iter().all(|entry| entry.kind == AttachmentKind::File));
}

#[test]
fn an_entry_says_an_image_is_one_and_leaves_the_kind_in_the_json() {
    let image = Attachment {
        kind: AttachmentKind::Image,
        ..attachment(7, AttachmentProof::Metadata)
    };
    let found = entries(&line(sent(vec![image])).1);

    assert_eq!(found[0].kind, AttachmentKind::Image);
    let json = serde_json::to_value(&found[0]).unwrap();
    assert_eq!(json["kind"], "image");
    assert_eq!(json["name"], "file-7.pdf");
}

#[test]
fn a_stored_attachment_and_a_deleted_message_name_theirs() {
    let stored = Payload::AttachmentStored(AttachmentStored {
        message_id: Uuid::from_u128(9),
        attachment: attachment(4, AttachmentProof::Metadata),
    });
    let deleted = Payload::MessageDeleted(push_audit::record::chat::MessageDeleted {
        message_id: Uuid::from_u128(9),
        erased_body: None,
        erased_attachments: vec![attachment(5, AttachmentProof::Metadata)],
    });
    let backfilled = Payload::MessageBackfilled(push_audit::record::backfill::MessageBackfilled {
        message_id: Uuid::from_u128(9),
        content_type: ContentType::Text,
        body: None,
        answer: None,
        attachments: vec![attachment(6, AttachmentProof::Metadata)],
        stored_sent_at: None,
        edited: false,
    });

    assert_eq!(
        entries(&line(stored).1)[0].attachment_id,
        Uuid::from_u128(4)
    );
    assert_eq!(
        entries(&line(deleted).1)[0].attachment_id,
        Uuid::from_u128(5)
    );
    assert_eq!(
        entries(&line(backfilled).1)[0].attachment_id,
        Uuid::from_u128(6)
    );
}

#[test]
fn a_record_without_attachments_and_an_unreadable_line_name_none() {
    let (_, plain) = line(sent(Vec::new()));

    assert!(entries(&plain).is_empty());
    assert!(entries("not a record line").is_empty());
}
