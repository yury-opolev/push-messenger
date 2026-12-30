//! Erasure and expiry in an export: sealed payloads are opened or reported unrecoverable, and
//! expired plain lines become withheld stubs.

use std::collections::BTreeSet;
use std::collections::HashMap;

use push_audit::record::system::ConversationRenamed;
use push_audit::retention::Policy;
use push_audit::{Label, Retention, verify_export_lines, verify_lines};
use push_blob::keys::LocalKeyWrapper;

use super::*;
use crate::erasure::{DataKeys, MemoryKeys, Month, Sealer};
use crate::export::retained::{Expiry, KEY_MISSING};
use crate::retention::subjects::{Deleted, SubjectError};

struct Deletions(HashMap<Uuid, Timestamp>);

#[async_trait]
impl Deleted for Deletions {
    async fn deleted_at(&mut self, subject: Uuid) -> Result<Option<Timestamp>, SubjectError> {
        Ok(self.0.get(&subject).copied())
    }
}

fn keys() -> Arc<MemoryKeys> {
    Arc::new(MemoryKeys::new(Arc::new(LocalKeyWrapper::from_keys(
        [3; 32], None,
    ))))
}

fn moment(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn retention(days: i64, legal_hold: bool) -> Retention {
    Retention {
        days: Some(days),
        deleted_account_days: Some(days),
        legal_hold,
    }
}

/// A day of records that people renamed conversations in, sealed when `sealer` is given.
async fn renamed_day(
    text: &str,
    subjects: &[u128],
    sealer: Option<&Sealer>,
) -> (Vec<String>, push_audit::Manifest) {
    let segment = Segment {
        day: day(text),
        shard: 0,
    };
    let mut writer = ChainWriter::new(segment, Hash::ZERO);
    let mut lines = Vec::new();
    for subject in subjects {
        let title = Some("private plans".to_string());
        let mut record = AuditRecord {
            id: Uuid::now_v7(),
            occurred_at: moment(&format!("{text}T10:00:00Z")),
            client_ts: None,
            actor: Actor::person(Uuid::from_u128(*subject)),
            conversation_id: None,
            members_at_time: None,
            correlation: None,
            config_version: "0".repeat(64),
            policy_version: None,
            body: Body::Plain(Payload::ConversationRenamed(ConversationRenamed { title })),
        };
        if let Some(sealer) = sealer {
            record = sealer.seal(record).await.unwrap();
        }
        let now = moment(&format!("{text}T10:00:01Z"));
        lines.push(writer.append(record, now).unwrap().text);
    }
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let described = vec![ManifestObject::describe("part-0", &text)];
    (lines, writer.manifest(described))
}

fn outcome(text: &str, lines: Vec<String>, manifest: push_audit::Manifest) -> DayOutcome {
    DayOutcome {
        report: DayReport::found(day(text), "archive", lines.len()),
        lines,
        manifest: Some(manifest),
    }
}

async fn read(setup: &Setup, name: &str) -> String {
    let path = format!("{}/{name}", setup.export_id);
    let bytes = setup.store.read(&path).await.unwrap().unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn a_shredded_payload_is_reported_unrecoverable_and_the_others_open() {
    let setup = setup(None);
    let store = keys();
    let sealer = Sealer::new(store.clone());
    let (lines, manifest) = renamed_day("2026-12-19", &[1, 2], Some(&sealer)).await;
    let reason: Label = "erasure_request".parse().unwrap();
    let month: Month = "2026-12".parse().unwrap();
    store
        .destroy(Uuid::from_u128(1), month, &BTreeSet::new(), &reason)
        .await
        .unwrap();
    let retained = Retained::new(Some(store.as_ref()), None);

    let finished = run_retained(
        &setup,
        vec![outcome("2026-12-19", lines.clone(), manifest.clone())],
        &request("2026-12-19", "2026-12-19"),
        retained,
    )
    .await
    .unwrap();

    let opened = read(&setup, "opened.jsonl").await;
    let entries: Vec<serde_json::Value> = opened
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let today = Timestamp(chrono::Utc::now()).day().to_string();
    assert_eq!(entries[0]["unrecoverable"], format!("erased {today}"));
    assert_eq!(entries[0]["reason"], "erasure_request");
    assert_eq!(entries[1]["payload"]["title"], "private plans");
    let records = read(&setup, "records.jsonl").await;
    assert_eq!(records.lines().collect::<Vec<_>>(), lines);
    assert!(!records.contains("private plans"));
    assert!(finished.package.files.contains_key("opened.jsonl"));
    assert!(verify_lines(&manifest, records.lines()).problems.is_empty());
}

#[tokio::test]
async fn a_payload_whose_key_is_missing_is_noted_on_its_day() {
    let setup = setup(None);
    let sealer = Sealer::new(keys());
    let (lines, manifest) = renamed_day("2026-12-19", &[1], Some(&sealer)).await;
    let empty = keys();

    let finished = run_retained(
        &setup,
        vec![outcome("2026-12-19", lines, manifest)],
        &request("2026-12-19", "2026-12-19"),
        Retained::new(Some(empty.as_ref()), None),
    )
    .await
    .unwrap();

    let opened = read(&setup, "opened.jsonl").await;
    assert!(
        opened.contains("\"unrecoverable\":\"key_missing\""),
        "{opened}"
    );
    assert_eq!(finished.report.days[0].notes, [KEY_MISSING]);
}

#[tokio::test]
async fn an_expired_plain_line_becomes_a_stub_and_the_package_still_verifies() {
    let setup = setup(None);
    let (lines, manifest) = renamed_day("2026-01-05", &[1, 2], None).await;
    let mut deleted = Deletions(HashMap::new());
    let policy = Policy::new(&retention(30, false));
    let expiry = Expiry::new(policy, &mut deleted, moment("2026-12-21T00:00:00Z"));

    run_retained(
        &setup,
        vec![outcome("2026-01-05", lines, manifest.clone())],
        &request("2026-01-05", "2026-01-05"),
        Retained::new(None, Some(expiry)),
    )
    .await
    .unwrap();

    let records = read(&setup, "records.jsonl").await;
    assert_eq!(records.lines().count(), 2);
    assert!(
        records
            .lines()
            .all(|line| line.contains("\"withheld\":\"retention_expired\""))
    );
    assert!(!records.contains("private plans"));
    let verified = verify_export_lines(&manifest, records.lines());
    assert!(verified.problems.is_empty());
    assert_eq!(verified.withheld.len(), 2);
    assert!(!verify_lines(&manifest, records.lines()).problems.is_empty());
    let report: serde_json::Value =
        serde_json::from_str(&read(&setup, "report.json").await).unwrap();
    assert_eq!(report["days"][0]["withheld"], 2);
}

#[tokio::test]
async fn a_legal_hold_and_a_young_record_keep_their_lines() {
    let (lines, _) = renamed_day("2026-12-01", &[1], None).await;
    let mut deleted = Deletions(HashMap::new());
    let cases = [
        (retention(30, true), "2027-06-01T00:00:00Z"),
        (retention(365, false), "2026-12-21T00:00:00Z"),
    ];

    for (retention, now) in cases {
        let expiry = Expiry::new(Policy::new(&retention), &mut deleted, moment(now));
        let shown = Retained::new(None, Some(expiry))
            .show(&lines[0])
            .await
            .unwrap();
        assert!(!shown.withheld);
        assert_eq!(shown.line, lines[0]);
    }
}

#[tokio::test]
async fn a_deleted_account_expires_by_the_deleted_account_period() {
    let (lines, _) = renamed_day("2026-12-01", &[1], None).await;
    let mut deleted = Deletions(HashMap::from([(
        Uuid::from_u128(1),
        moment("2026-12-02T00:00:00Z"),
    )]));
    let retention = Retention {
        days: Some(365),
        deleted_account_days: Some(7),
        legal_hold: false,
    };
    let expiry = Expiry::new(
        Policy::new(&retention),
        &mut deleted,
        moment("2026-12-21T00:00:00Z"),
    );

    let shown = Retained::new(None, Some(expiry))
        .show(&lines[0])
        .await
        .unwrap();

    assert!(shown.withheld);
}
