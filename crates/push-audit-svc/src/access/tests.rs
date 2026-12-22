use push_audit::record::ActorKind;

use super::*;

fn entry(action: AccessAction) -> AccessEntry {
    AccessEntry {
        actor: AdminActor {
            id: Uuid::from_u128(7),
            session: "entra:tenant".into(),
            client_ip: Some("192.0.2.5".into()),
        },
        action,
        filter: None,
        records: Some(3),
        target: Some("/var/push-audit-exports/case-1".into()),
        export_id: Some(Uuid::from_u128(9)),
    }
}

fn at() -> chrono::DateTime<Utc> {
    "2026-12-21T12:00:00.123456Z".parse().unwrap()
}

#[test]
fn an_access_record_names_the_admin_the_action_and_the_target() {
    let at = at();

    let record = access_record("c0ffee", &entry(AccessAction::Export), at);

    assert_eq!(record.actor.kind, ActorKind::Admin);
    assert_eq!(record.actor.id, Uuid::from_u128(7));
    assert_eq!(record.actor.session_id.as_deref(), Some("entra:tenant"));
    assert_eq!(record.actor.client_ip.as_deref(), Some("192.0.2.5"));
    assert_eq!(record.config_version, "c0ffee");
    assert_eq!(record.occurred_at, Timestamp(at));
    let Body::Plain(Payload::TrailAccessed(accessed)) = record.body else {
        panic!("an audit.access record");
    };
    assert_eq!(accessed.action, AccessAction::Export);
    assert_eq!(accessed.records, Some(3));
    assert_eq!(accessed.export_id, Some(Uuid::from_u128(9)));
    assert_eq!(
        accessed.target.as_deref(),
        Some("/var/push-audit-exports/case-1")
    );
}

#[test]
fn an_access_record_reads_back_as_a_record_the_drain_accepts() {
    let record = access_record("c0ffee", &entry(AccessAction::Status), at());
    let value = serde_json::to_value(&record).unwrap();

    assert!(push_audit::canonical_json(&value).is_ok());
    assert_eq!(
        serde_json::from_value::<AuditRecord>(value).unwrap(),
        record
    );
}
