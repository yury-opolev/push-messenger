use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use object_store::memory::InMemory;
use push_audit::record::trail::OptOutChanged;
use push_audit::record::{Actor, AuditRecord, Body, Day, Payload, Timestamp};
use push_audit::{ChainWriter, Hash, ManifestObject, Segment};

use super::*;
use crate::access::AccessError;
use crate::export::package::StorePackage;
use crate::export::plan::{GapReason, Source};
use crate::sink::TrailStore;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn lines_and_manifest(text: &str, count: u128) -> (Vec<String>, push_audit::Manifest) {
    let segment = Segment {
        day: day(text),
        shard: 0,
    };
    let mut writer = ChainWriter::new(segment, Hash::ZERO);
    let lines: Vec<String> = (1..=count)
        .map(|number| {
            let record = AuditRecord {
                id: Uuid::now_v7(),
                occurred_at: Timestamp(chrono::Utc::now()),
                client_ts: None,
                actor: Actor::person(Uuid::from_u128(number)),
                conversation_id: None,
                members_at_time: None,
                correlation: None,
                config_version: "0".repeat(64),
                policy_version: None,
                body: Body::Plain(Payload::OptOutChanged(OptOutChanged {
                    subject: Uuid::from_u128(number),
                    opted_out: true,
                })),
            };
            writer
                .append(record, Timestamp(chrono::Utc::now()))
                .unwrap()
                .text
        })
        .collect();
    let object = push_audit::ArchiveObject {
        name: "part-0".into(),
        text: lines.iter().map(|line| format!("{line}\n")).collect(),
    };
    let described = vec![ManifestObject::describe(&object.name, &object.text)];
    (lines, writer.manifest(described))
}

fn found_day(text: &str, count: u128) -> DayOutcome {
    let (lines, manifest) = lines_and_manifest(text, count);
    DayOutcome {
        report: DayReport::found(day(text), "archive", lines.len()),
        lines,
        manifest: Some(manifest),
    }
}

fn gap_day(text: &str) -> DayOutcome {
    DayOutcome {
        lines: Vec::new(),
        report: DayReport::gap(day(text), &GapReason::NotFinalized),
        manifest: None,
    }
}

struct Scripted(VecDeque<DayOutcome>);

#[async_trait]
impl DaySource for Scripted {
    async fn day(&mut self, _: &DayPlan, _: &mut Matcher) -> Result<DayOutcome, ExportError> {
        Ok(self
            .0
            .pop_front()
            .expect("one outcome for each planned day"))
    }
}

/// An access log that notes whether the package was published when it was asked to record.
struct Log {
    store: TrailStore,
    export_id: Uuid,
    fail: bool,
    entries: Mutex<Vec<AccessEntry>>,
    published_at_record: Mutex<Option<bool>>,
}

#[async_trait]
impl AccessLog for Log {
    async fn record(&self, entry: &AccessEntry) -> Result<(), AccessError> {
        let name = format!("{}/{PACKAGE_FILE}", self.export_id);
        let published = self.store.read(&name).await.unwrap().is_some();
        *self.published_at_record.lock().unwrap() = Some(published);
        if self.fail {
            return Err(AccessError::Queue("the outbox is down".into()));
        }
        self.entries.lock().unwrap().push(entry.clone());
        Ok(())
    }
}

struct Setup {
    store: TrailStore,
    package: StorePackage,
    log: Log,
    export_id: Uuid,
}

fn setup(fail: bool) -> Setup {
    let store = TrailStore::new(Arc::new(InMemory::new()));
    let export_id = Uuid::from_u128(42);
    Setup {
        package: StorePackage::new(store.clone(), export_id),
        log: Log {
            store: store.clone(),
            export_id,
            fail,
            entries: Mutex::default(),
            published_at_record: Mutex::default(),
        },
        store,
        export_id,
    }
}

fn request(from: &str, to: &str) -> ExportRequest {
    ExportRequest {
        range: DayRange {
            from: day(from),
            to: day(to),
        },
        conversation: None,
        actor: None,
        target: "/var/push-audit-exports/case-1".into(),
    }
}

fn admin() -> AdminActor {
    AdminActor {
        id: Uuid::nil(),
        session: "operator-token".into(),
        client_ip: Some("192.0.2.1".into()),
    }
}

fn exports() -> Exports {
    Exports {
        allowed_targets: vec!["/var/push-audit-exports".into()],
        expiry_days: 30,
        label: "Confidential".into(),
    }
}

async fn run(
    setup: &Setup,
    outcomes: Vec<DayOutcome>,
    request: &ExportRequest,
) -> Result<Finished, ExportError> {
    let plans: Vec<DayPlan> = outcomes
        .iter()
        .map(|outcome| DayPlan {
            day: outcome.report.day,
            source: Source::OpenDay,
            hot_mismatch: false,
        })
        .collect();
    let mut source = Scripted(outcomes.into());
    let exports = exports();
    let job = Job {
        source: &mut source,
        package: &setup.package,
        access: &setup.log,
        exports: &exports,
        plans,
        anchor: None,
    };
    run_export(job, request, &admin(), setup.export_id).await
}

async fn names(setup: &Setup) -> Vec<String> {
    setup
        .store
        .list(&setup.export_id.to_string())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_export_writes_its_files_and_publishes_package_json_last() {
    let setup = setup(false);
    let outcomes = vec![found_day("2026-12-19", 2), found_day("2026-12-20", 1)];

    let finished = run(&setup, outcomes, &request("2026-12-19", "2026-12-20"))
        .await
        .unwrap();

    let folder = setup.export_id;
    let expected: Vec<String> = [
        "attachments.jsonl",
        "manifests/0/2026-12-19.json",
        "manifests/0/2026-12-20.json",
        "package.json",
        "records.jsonl",
        "report.json",
    ]
    .iter()
    .map(|name| format!("{folder}/{name}"))
    .collect();
    assert_eq!(names(&setup).await, expected);
    assert_eq!(*setup.log.published_at_record.lock().unwrap(), Some(false));
    assert_eq!(finished.report.records(), 3);
    assert!(finished.report.complete);
    assert_eq!(finished.package.records, 3);
    assert_eq!(finished.package.label, "Confidential");
    assert_eq!(finished.package.files.len(), 5);
    let records = setup
        .store
        .read(&format!("{folder}/records.jsonl"))
        .await
        .unwrap();
    assert_eq!(
        records
            .unwrap()
            .iter()
            .filter(|byte| **byte == b'\n')
            .count(),
        3
    );
}

#[tokio::test]
async fn an_export_records_who_asked_what_and_how_many_records_before_publishing() {
    let setup = setup(false);

    run(
        &setup,
        vec![found_day("2026-12-19", 2)],
        &request("2026-12-19", "2026-12-19"),
    )
    .await
    .unwrap();

    let entries = setup.log.entries.lock().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].action, AccessAction::Export);
    assert_eq!(entries[0].records, Some(2));
    assert_eq!(
        entries[0].target.as_deref(),
        Some("/var/push-audit-exports/case-1")
    );
    assert_eq!(entries[0].actor, admin());
    let filter = entries[0].filter.as_ref().unwrap();
    assert_eq!(
        (filter.from_day, filter.to_day),
        (day("2026-12-19"), day("2026-12-19"))
    );
}

#[tokio::test]
async fn an_access_record_that_cannot_be_queued_leaves_no_package() {
    let setup = setup(true);

    let failed = run(
        &setup,
        vec![found_day("2026-12-19", 2)],
        &request("2026-12-19", "2026-12-19"),
    )
    .await;

    assert!(matches!(failed, Err(ExportError::Access(_))));
    assert!(names(&setup).await.is_empty());
}

#[tokio::test]
async fn a_day_that_cannot_be_read_stops_the_export_and_deletes_the_files() {
    struct Broken;
    #[async_trait]
    impl DaySource for Broken {
        async fn day(&mut self, _: &DayPlan, _: &mut Matcher) -> Result<DayOutcome, ExportError> {
            Err(ExportError::Unreadable("a line".into()))
        }
    }
    let setup = setup(false);
    let exports = exports();
    let job = Job {
        source: &mut Broken,
        package: &setup.package,
        access: &setup.log,
        exports: &exports,
        plans: vec![DayPlan {
            day: day("2026-12-19"),
            source: Source::OpenDay,
            hot_mismatch: false,
        }],
        anchor: None,
    };

    let failed = run_export(
        job,
        &request("2026-12-19", "2026-12-19"),
        &admin(),
        setup.export_id,
    )
    .await;

    assert!(matches!(failed, Err(ExportError::Unreadable(_))));
    assert!(names(&setup).await.is_empty());
    assert!(setup.log.entries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn gaps_are_reported_and_make_the_export_incomplete() {
    let setup = setup(false);
    let outcomes = vec![found_day("2026-12-19", 1), gap_day("2026-12-20")];

    let finished = run(&setup, outcomes, &request("2026-12-19", "2026-12-20"))
        .await
        .unwrap();

    assert!(!finished.report.complete);
    assert_eq!(finished.report.days[1].gap, Some("not_finalized"));
    let report = setup
        .store
        .read(&format!("{}/report.json", setup.export_id))
        .await
        .unwrap()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&report).unwrap();
    assert_eq!(json["complete"], false);
    assert_eq!(json["member_seed"], "none");
}

#[test]
fn the_request_states_its_filters_for_the_matcher_and_the_access_record() {
    let mut request = request("2026-12-01", "2026-12-02");
    request.conversation = Some(Uuid::from_u128(10));
    request.actor = Some((Uuid::from_u128(2), ActorRole::Member));

    let query = request.query();
    let filter = request.filter();

    assert_eq!(query.conversation, Some(Uuid::from_u128(10)));
    assert_eq!(filter.conversation_id, Some(Uuid::from_u128(10)));
    let actor = filter.actor.unwrap();
    assert_eq!(
        (actor.id, actor.mode),
        (Uuid::from_u128(2), FilterMode::Member)
    );
}
