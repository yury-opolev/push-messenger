//! The record schema: pinned lines for every kind, families and reading lines back.

use std::collections::BTreeSet;

use push_audit::record::Body;
use push_audit::record::agent::{ActionTaken, PermissionDecided};
use push_audit::record::chat::{
    Attachment, AttachmentKind, AttachmentProof, ContentType, MessageSent, ScanState,
};
use push_audit::record::system::HeldActionDecided;
use push_audit::record::trail::ConfigApplied;
use push_audit::record::{Day, Payload, RecordKind, Timestamp};
use push_audit::{CanonicalError, ChainWriter, EventFamily, Hash, Segment, decode_line};
use serde_json::json;

use crate::samples::{at, record, samples};

const PINNED: &str = include_str!("../fixtures/records.jsonl");

fn segment() -> Segment {
    Segment {
        day: "2026-12-20".parse().unwrap(),
        shard: 0,
    }
}

fn sample_lines() -> Vec<String> {
    let mut writer = ChainWriter::new(segment(), Hash::ZERO);
    samples()
        .into_iter()
        .map(|sample| {
            writer
                .append(sample, at("2026-12-20T09:30:01.000000Z"))
                .unwrap()
                .text
        })
        .collect()
}

#[test]
fn every_kind_has_a_sample() {
    let sampled: BTreeSet<_> = samples()
        .iter()
        .map(|sample| sample.body.kind().as_str())
        .collect();
    let all: BTreeSet<_> = RecordKind::ALL.iter().map(|kind| kind.as_str()).collect();

    assert_eq!(sampled, all);
}

#[test]
fn every_kind_is_written_as_its_pinned_line() {
    let lines = sample_lines();
    let pinned: Vec<_> = PINNED.lines().collect();

    assert_eq!(lines.len(), pinned.len(), "{}", lines.join("\n"));
    for (line, expected) in lines.iter().zip(pinned) {
        assert_eq!(line, expected);
    }
}

#[test]
fn a_pinned_line_reads_back_as_its_record() {
    for ((line, sample), seq) in PINNED.lines().zip(samples()).zip(1..) {
        let chained = decode_line(line).unwrap();

        assert_eq!(chained.record, sample);
        assert_eq!(chained.seq, seq);
        assert_eq!(chained.day, segment().day);
    }
}

#[test]
fn a_line_of_another_schema_version_is_refused() {
    let line = PINNED.lines().next().unwrap().replace("\"v\":1", "\"v\":2");

    assert!(decode_line(&line).is_err());
}

#[test]
fn a_record_with_a_float_is_refused_and_leaves_the_chain_as_it_was() {
    let mut writer = ChainWriter::new(segment(), Hash::ZERO);
    let float = record(Payload::ConfigApplied(ConfigApplied {
        settings: json!({ "ratio": 0.5 }),
        previous_version: None,
    }));

    let refused = writer.append(float, at("2026-12-20T09:30:01.000000Z"));

    assert_eq!(
        refused.unwrap_err(),
        CanonicalError::Float("/payload/settings/ratio".to_string())
    );
    assert_eq!(writer.records(), 0);
    assert_eq!(writer.last_hash(), Hash::ZERO);
}

#[test]
fn each_kind_belongs_to_its_family() {
    let families = [
        (RecordKind::MessageSent, Some(EventFamily::Messages)),
        (RecordKind::MessageEdited, Some(EventFamily::Edits)),
        (RecordKind::MessageDeleted, Some(EventFamily::Deletes)),
        (RecordKind::AttachmentStored, Some(EventFamily::Attachments)),
        (
            RecordKind::AttachmentScanned,
            Some(EventFamily::Attachments),
        ),
        (RecordKind::CallEnded, Some(EventFamily::Calls)),
        (RecordKind::MessageBackfilled, Some(EventFamily::Messages)),
        (
            RecordKind::ConversationBackfilled,
            Some(EventFamily::System),
        ),
        (RecordKind::BackfillStarted, None),
        (RecordKind::BackfillFinished, None),
        (RecordKind::MembershipChanged, Some(EventFamily::System)),
        (RecordKind::McpCall, Some(EventFamily::AgentActions)),
        (RecordKind::SinkOutage, None),
    ];

    for (kind, family) in families {
        assert_eq!(kind.family(), family, "{}", kind.as_str());
    }
}

#[test]
fn a_kind_reads_back_from_its_name() {
    for kind in RecordKind::ALL {
        assert_eq!(RecordKind::from_name(kind.as_str()), Some(*kind));
    }
    assert_eq!(RecordKind::from_name("message.unknown"), None);
}

#[test]
fn a_timestamp_is_written_in_utc_with_microseconds() {
    let local: Timestamp = "2026-12-20T10:30:00.5+01:00".parse().unwrap();

    assert_eq!(local.to_string(), "2026-12-20T09:30:00.500000Z");
    assert_eq!(local.day().to_string(), "2026-12-20");
    assert!("yesterday".parse::<Timestamp>().is_err());
}

#[test]
fn a_day_follows_the_one_before() {
    let day: Day = "2026-12-31".parse().unwrap();

    assert_eq!(day.next().unwrap().to_string(), "2027-01-01");
    assert_eq!(Day(chrono::NaiveDate::MAX).next(), None);
    assert!("2026-13-01".parse::<Day>().is_err());
}

/// The pinned line of a kind.
fn pinned(kind: &str) -> &'static str {
    let tag = format!("\"kind\":\"{kind}\"");
    PINNED.lines().find(|line| line.contains(&tag)).unwrap()
}

#[test]
fn a_line_with_a_repeated_key_is_refused() {
    let line = pinned("message.sent");
    let top = line.replacen('{', "{\"config_version\":\"forged\",", 1);
    let nested = line.replacen("\"payload\":{", "\"payload\":{\"body\":\"forged\",", 1);

    assert!(decode_line(line).is_ok());
    assert!(decode_line(&top).is_err());
    assert!(decode_line(&nested).is_err());
}

#[test]
fn a_line_with_an_unknown_or_extra_field_is_refused() {
    let line = pinned("message.sent");
    let altered = [
        line.replacen('{', "{\"extra\":1,", 1),
        line.replacen("\"payload\":{", "\"payload\":{\"extra\":1,", 1),
        line.replacen("\"actor\":{", "\"actor\":{\"extra\":1,", 1),
        line.replacen('{', "{\"policy_version\":null,", 1),
    ];

    for text in altered {
        assert!(decode_line(&text).is_err(), "{text}");
    }
}

#[test]
fn a_line_must_have_either_a_payload_or_a_sealed_payload() {
    let sealed = PINNED
        .lines()
        .find(|line| line.contains("\"sealed\":"))
        .unwrap();
    let neither = sealed.replace("\"sealed\":", "\"other\":");
    let both = pinned("message.sent").replacen(
        "\"payload\":",
        "\"sealed\":{\"ciphertext\":\"AgME\",\"key_id\":\"k\",\"nonce\":\"AQ==\"},\"payload\":",
        1,
    );

    assert!(decode_line(sealed).is_ok());
    assert!(decode_line(&neither).is_err());
    assert!(decode_line(&both).is_err());
}

#[test]
fn free_text_in_agent_metadata_is_refused_when_read() {
    let tool = pinned("mcp.call").replace("\"read_file\"", "\"read the file\"");
    let reason = pinned("agent.action").replace(
        "\"needs_owner_approval\"",
        "\"owner said password=hunter2\"",
    );

    assert!(decode_line(pinned("mcp.call")).is_ok());
    assert!(decode_line(&tool).is_err());
    assert!(decode_line(&reason).is_err());
}

#[test]
fn a_held_action_and_its_decision_share_the_action_id() {
    let action = decode_line(pinned("agent.action")).unwrap().record.body;
    let decision = decode_line(pinned("held_action.decided"))
        .unwrap()
        .record
        .body;

    let action_id = match action {
        push_audit::record::Body::Plain(Payload::ActionTaken(ActionTaken {
            action_id, ..
        })) => action_id,
        other => panic!("{other:?}"),
    };
    assert!(matches!(
        decision,
        push_audit::record::Body::Plain(Payload::HeldActionDecided(HeldActionDecided { action_id: decided, .. }))
            if decided == action_id
    ));
}

#[test]
fn an_attachment_keeps_its_hash_only_with_hash_or_bytes() {
    let base = json!({
        "attachment_id": crate::samples::id(40),
        "name": "plan.pdf",
        "content_type": "application/pdf",
        "size": 2048,
    });
    let with = |extra: serde_json::Value| {
        let mut value = base.clone();
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value::<Attachment>(value).map(|attachment| attachment.proof)
    };
    let sha256 = "07".repeat(32);

    assert_eq!(with(json!({})).unwrap(), AttachmentProof::Metadata);
    assert_eq!(
        with(json!({ "sha256": sha256 })).unwrap(),
        AttachmentProof::Hash(Hash([7; 32]))
    );
    assert_eq!(
        with(json!({ "sha256": sha256, "object": "attachments/40" })).unwrap(),
        AttachmentProof::Bytes {
            sha256: Hash([7; 32]),
            object: "attachments/40".to_string()
        }
    );
    assert!(with(json!({ "object": "attachments/40" })).is_err());
}

#[test]
fn an_image_line_from_before_files_reads_back_with_the_defaults() {
    let line = PINNED.lines().next().unwrap();

    let Body::Plain(Payload::MessageSent(sent)) = decode_line(line).unwrap().record.body else {
        panic!("not a message.sent");
    };

    assert!(!line.contains("\"scan_state\"") && !line.contains("\"kind\":\"image\""));
    assert_eq!(sent.attachments[0].kind, AttachmentKind::Image);
    assert_eq!(sent.attachments[0].scan_state, ScanState::None);
}

#[test]
fn a_file_line_carries_its_kind_and_name_and_hash_as_the_mode_allows() {
    let lines: Vec<_> = PINNED
        .lines()
        .filter(|line| line.contains("report.tar.gz"))
        .collect();

    assert_eq!(lines.len(), 3);
    assert!(lines.iter().all(|line| line.contains("\"kind\":\"file\"")));
    let [metadata, hash, bytes] = [lines[0], lines[1], lines[2]];
    assert!(!metadata.contains("\"sha256\"") && !metadata.contains("\"scan_state\""));
    assert!(hash.contains("\"sha256\"") && hash.contains("\"scan_state\":\"pending\""));
    assert!(!hash.contains("\"object\""));
    assert!(bytes.contains("\"object\":\"attachments/2026-12-20/41\""));
    for line in lines {
        assert!(decode_line(line).is_ok(), "{line}");
    }
}

#[test]
fn metadata_leaves_bodies_out_of_the_line() {
    let mut writer = ChainWriter::new(segment(), Hash::ZERO);
    let metadata = record(Payload::MessageSent(MessageSent {
        message_id: crate::samples::id(30),
        client_msg_id: None,
        content_type: ContentType::Rich,
        body: None,
        answer: None,
        attachments: Vec::new(),
    }));

    let line = writer
        .append(metadata, at("2026-12-20T09:30:01.000000Z"))
        .unwrap()
        .text;

    assert!(
        line.contains(r#""payload":{"content_type":"rich","message_id":"#),
        "{line}"
    );
}

#[test]
fn a_permission_decision_keeps_the_time_its_prompt_opened() {
    let pinned_line = decode_line(pinned("permission.decided")).unwrap();
    let Body::Plain(Payload::PermissionDecided(mut decided)) = pinned_line.record.body else {
        panic!("not a permission record");
    };
    assert_eq!(decided.opened_at, None);

    decided.opened_at = Some(at("2026-12-20T09:29:00.000000Z"));
    let text = serde_json::to_string(&decided).unwrap();

    assert!(
        text.contains("\"opened_at\":\"2026-12-20T09:29:00.000000Z\""),
        "{text}"
    );
    assert_eq!(
        serde_json::from_str::<PermissionDecided>(&text).unwrap(),
        decided
    );
}

#[test]
fn refused_arguments_are_a_flag_of_their_own_that_older_lines_lack() {
    let line = decode_line(pinned("agent.action")).unwrap();
    let Body::Plain(Payload::ActionTaken(mut action)) = line.record.body else {
        panic!("not an action record");
    };
    assert!(!action.arguments_refused);
    assert!(
        !serde_json::to_string(&action)
            .unwrap()
            .contains("arguments_refused")
    );

    action.arguments_refused = true;
    let text = serde_json::to_string(&action).unwrap();

    assert!(text.contains("\"arguments_refused\":true"), "{text}");
    assert_eq!(serde_json::from_str::<ActionTaken>(&text).unwrap(), action);
}
