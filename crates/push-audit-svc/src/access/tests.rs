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

#[test]
fn a_filter_names_the_role_of_the_actor_and_the_days() {
    let range = DayRange {
        from: "2026-12-01".parse().unwrap(),
        to: "2026-12-02".parse().unwrap(),
    };
    let who = Uuid::from_u128(4);

    let modes: Vec<_> = [ActorRole::Author, ActorRole::Member, ActorRole::Both]
        .into_iter()
        .map(|role| {
            access_filter(range, None, Some((who, role)))
                .actor
                .unwrap()
                .mode
        })
        .collect();

    assert_eq!(
        modes,
        [FilterMode::Author, FilterMode::Member, FilterMode::Both]
    );
    let plain = access_filter(range, Some(Uuid::from_u128(5)), None);
    assert_eq!(plain.conversation_id, Some(Uuid::from_u128(5)));
    assert_eq!((plain.from_day, plain.to_day), (range.from, range.to));
}

#[derive(Clone, Default)]
struct Lines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_security_line_names_the_admin_and_the_action_and_no_token() {
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .finish();

    tracing::subscriber::with_default(subscriber, || {
        security_line(&entry(AccessAction::Export));
    });

    let logged = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    for part in [
        "audit.admin.access",
        "Export",
        "entra:tenant",
        "192.0.2.5",
        "case-1",
    ] {
        assert!(logged.contains(part), "{part} in {logged}");
    }
}
