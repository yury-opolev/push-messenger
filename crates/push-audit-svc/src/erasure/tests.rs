use std::collections::BTreeSet;
use std::sync::Arc;

use push_audit::Label;
use push_audit::record::system::ConversationRenamed;
use push_audit::record::trail::OptOutChanged;
use push_audit::record::{Actor, AuditRecord, Body, Day, Payload, SealedBody};
use push_blob::keys::LocalKeyWrapper;
use uuid::Uuid;

use super::*;

fn keys() -> MemoryKeys {
    MemoryKeys::new(Arc::new(LocalKeyWrapper::from_keys([7; 32], None)))
}

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn month(text: &str) -> Month {
    text.parse().unwrap()
}

fn reason() -> Label {
    "erasure_request".parse().unwrap()
}

fn record(actor: Actor, body: Payload) -> AuditRecord {
    AuditRecord {
        id: Uuid::now_v7(),
        occurred_at: "2026-12-20T09:00:00Z".parse().unwrap(),
        client_ts: None,
        actor,
        conversation_id: None,
        members_at_time: None,
        correlation: None,
        config_version: "0".repeat(64),
        policy_version: None,
        body: Body::Plain(body),
    }
}

fn renamed(actor: Actor) -> AuditRecord {
    let title = Some("secret plans".to_string());
    record(
        actor,
        Payload::ConversationRenamed(ConversationRenamed { title }),
    )
}

fn sealed_of(record: &AuditRecord) -> &SealedBody {
    match &record.body {
        Body::Sealed(sealed) => sealed,
        Body::Plain(_) => panic!("the record is in the clear"),
    }
}

#[test]
fn months_and_key_ids_are_written_and_read_back() {
    let id = KeyId {
        subject: Uuid::from_u128(5),
        month: month("2026-02"),
        generation: 3,
    };

    assert_eq!(id.to_string().parse::<KeyId>().unwrap(), id);
    assert_eq!(month("2026-02").last_day().to_string(), "2026-02-28");
    assert_eq!(month("2026-12").last_day().to_string(), "2026-12-31");
    assert_eq!(
        Month::ending_before(day("2026-03-01")),
        Some(month("2026-02"))
    );
    assert_eq!(
        Month::ending_before(day("2026-02-28")),
        Some(month("2026-01"))
    );
    assert_eq!(
        Month::ending_before(day("2026-02-01")),
        Some(month("2026-01"))
    );
    for bad in ["", "a/b/c", "x/2026-02/1/extra"] {
        assert!(bad.parse::<KeyId>().is_err(), "{bad}");
    }
}

#[tokio::test]
async fn a_month_keeps_one_key_until_it_is_destroyed() {
    let store = keys();
    let subject = Uuid::from_u128(1);

    let (first, key) = store.current(subject, month("2026-12")).await.unwrap();
    let (again, same) = store.current(subject, month("2026-12")).await.unwrap();
    let (other_month, _) = store.current(subject, month("2027-01")).await.unwrap();
    let (other_subject, _) = store
        .current(Uuid::from_u128(2), month("2026-12"))
        .await
        .unwrap();

    assert_eq!((first, key), (again, same));
    assert_eq!(first.generation, 1);
    assert_ne!(other_month, first);
    assert_ne!(other_subject, first);
}

#[tokio::test]
async fn a_destroyed_key_is_gone_and_the_next_record_gets_a_new_generation() {
    let store = keys();
    let subject = Uuid::from_u128(1);
    let (first, _) = store.current(subject, month("2026-12")).await.unwrap();
    store.current(subject, month("2027-02")).await.unwrap();

    let months = store
        .destroy(subject, month("2027-01"), &BTreeSet::new(), &reason())
        .await
        .unwrap();
    let (next, _) = store.current(subject, month("2026-12")).await.unwrap();

    assert_eq!(months, [month("2026-12")]);
    assert_eq!(next.generation, 2);
    assert!(matches!(
        store.find(&first).await.unwrap(),
        KeyState::Destroyed { ref reason, .. } if reason == "erasure_request"
    ));
    assert!(matches!(
        store.find(&next).await.unwrap(),
        KeyState::Live(_)
    ));
    let (kept, _) = store.current(subject, month("2027-02")).await.unwrap();
    assert_eq!(kept.generation, 1);
    let unknown = KeyId {
        generation: 9,
        ..first
    };
    assert!(matches!(
        store.find(&unknown).await.unwrap(),
        KeyState::Missing
    ));
}

#[tokio::test]
async fn a_destruction_stays_unrecorded_until_it_is_marked() {
    let store = keys();
    let subject = Uuid::from_u128(1);
    store.current(subject, month("2026-12")).await.unwrap();
    store
        .destroy(subject, month("2026-12"), &BTreeSet::new(), &reason())
        .await
        .unwrap();

    let waiting = store.unrecorded().await.unwrap();
    store
        .mark_recorded(subject, &[month("2026-12")])
        .await
        .unwrap();

    assert_eq!(
        waiting,
        [Destruction {
            subject,
            months: vec![month("2026-12")],
            reason: "erasure_request".into(),
        }]
    );
    assert_eq!(store.unrecorded().await.unwrap(), []);
}

#[tokio::test]
async fn a_sealed_payload_opens_to_what_was_sealed() {
    let store = Arc::new(keys());
    let sealer = Sealer::new(store.clone());
    let person = Actor::person(Uuid::from_u128(1));
    let plain = renamed(person);

    let sealed = sealer.seal(plain.clone()).await.unwrap();

    let body = sealed_of(&sealed);
    assert_eq!(sealed.body.kind(), plain.body.kind());
    assert!(
        body.sealed
            .key_id
            .starts_with(&Uuid::from_u128(1).to_string())
    );
    assert!(body.sealed.key_id.ends_with("/2026-12/1"));
    let text = serde_json::to_string(&sealed).unwrap();
    assert!(!text.contains("secret plans"), "{text}");
    let opened = open(body, sealed.id, store.as_ref()).await.unwrap();
    let Body::Plain(expected) = plain.body else {
        unreachable!()
    };
    assert_eq!(opened, Opened::Payload(expected));
}

#[tokio::test]
async fn records_of_the_trail_the_service_and_admins_stay_in_the_clear() {
    let sealer = Sealer::new(Arc::new(keys()));
    let opt_out = Payload::OptOutChanged(OptOutChanged {
        subject: Uuid::from_u128(1),
        opted_out: true,
    });
    let rename = || Payload::ConversationRenamed(ConversationRenamed { title: None });
    let cases = [
        record(Actor::person(Uuid::from_u128(1)), opt_out),
        record(Actor::service(), rename()),
        record(Actor::admin(Uuid::from_u128(2), "operator-token"), rename()),
    ];

    for case in cases {
        assert!(!should_seal(&case));
        assert_eq!(sealer.seal(case.clone()).await.unwrap(), case);
    }
    assert!(should_seal(&record(
        Actor::agent(Uuid::from_u128(3), Uuid::from_u128(4)),
        rename()
    )));
}

#[tokio::test]
async fn a_changed_record_kind_or_key_does_not_open() {
    let store = Arc::new(keys());
    let sealer = Sealer::new(store.clone());
    let sealed = sealer
        .seal(renamed(Actor::person(Uuid::from_u128(1))))
        .await
        .unwrap();
    let body = sealed_of(&sealed).clone();

    let other_record = open(&body, Uuid::now_v7(), store.as_ref()).await;
    let other_kind = SealedBody {
        kind: push_audit::record::RecordKind::MessageSent,
        ..body.clone()
    };
    let other_kind = open(&other_kind, sealed.id, store.as_ref()).await;
    let mut flipped = body.clone();
    flipped.sealed.ciphertext.0[0] ^= 1;
    let flipped = open(&flipped, sealed.id, store.as_ref()).await;
    let mut short = body.clone();
    short.sealed.nonce.0.pop();
    let short = open(&short, sealed.id, store.as_ref()).await;

    for result in [other_record, other_kind, flipped, short] {
        assert!(matches!(result, Err(KeyError::Invalid(_))), "{result:?}");
    }
}

#[tokio::test]
async fn a_shredded_payload_is_unrecoverable_and_an_unknown_key_is_missing() {
    let store = Arc::new(keys());
    let sealer = Sealer::new(store.clone());
    let subject = Uuid::from_u128(1);
    let sealed = sealer.seal(renamed(Actor::person(subject))).await.unwrap();
    let body = sealed_of(&sealed);
    store
        .destroy(subject, month("2026-12"), &BTreeSet::new(), &reason())
        .await
        .unwrap();

    let shredded = open(body, sealed.id, store.as_ref()).await.unwrap();
    let mut elsewhere = body.clone();
    elsewhere.sealed.key_id = format!("{subject}/2026-12/9");
    let missing = open(&elsewhere, sealed.id, store.as_ref()).await.unwrap();

    assert!(matches!(
        shredded,
        Opened::Unrecoverable { since: Some(_), ref reason } if reason == "erasure_request"
    ));
    assert_eq!(
        missing,
        Opened::Unrecoverable {
            since: None,
            reason: "key_missing".into()
        }
    );
}

#[tokio::test]
async fn a_record_queued_before_an_erasure_is_sealed_unreadable_and_a_later_one_gets_a_new_key() {
    let store = Arc::new(keys());
    let sealer = Sealer::new(store.clone());
    let person = Actor::person(Uuid::from_u128(1));
    sealer.seal(renamed(person.clone())).await.unwrap();
    store
        .destroy(
            Uuid::from_u128(1),
            month("2026-12"),
            &BTreeSet::new(),
            &reason(),
        )
        .await
        .unwrap();
    let mut later = renamed(person.clone());
    later.occurred_at = "2099-12-20T09:00:00Z".parse().unwrap();

    let queued_before = sealer.seal(renamed(person)).await.unwrap();
    let after = sealer.seal(later).await.unwrap();

    let opened = open(sealed_of(&queued_before), queued_before.id, store.as_ref())
        .await
        .unwrap();
    assert!(
        matches!(opened, Opened::Unrecoverable { since: Some(_), .. }),
        "{opened:?}"
    );
    assert!(
        sealed_of(&queued_before)
            .sealed
            .key_id
            .ends_with("/2026-12/1")
    );
    assert!(sealed_of(&after).sealed.key_id.contains("/2099-12/"));
    assert!(matches!(
        open(sealed_of(&after), after.id, store.as_ref())
            .await
            .unwrap(),
        Opened::Payload(_)
    ));
}
