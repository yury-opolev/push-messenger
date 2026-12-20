//! The record schema: pinned lines for every kind, families and reading lines back.

use std::collections::BTreeSet;

use push_audit::record::chat::{ContentType, MessageSent};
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
        (RecordKind::CallEnded, Some(EventFamily::Calls)),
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

    assert_eq!(day.next().to_string(), "2027-01-01");
    assert!("2026-13-01".parse::<Day>().is_err());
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
