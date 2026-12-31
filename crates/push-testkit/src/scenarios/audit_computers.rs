//! The audit trail's records of a person's computers.

use push_audit::record::system::{ComputerChanged, ComputerStep, ConnectedBy, EndedBy};
use push_audit::record::{ActorKind, AuditRecord, Payload};
use push_audit::{AuditConfig, Content, EventFamily};
use push_domain::{ComputerChange, ComputerChangeStep, ComputerId, UserId};
use uuid::Uuid;

use super::audit::{audited, enabled, opt_out, payload, people_may_opt_out, records};
use super::audit_system::{of_kind, system_only};
use crate::{Backend, Case, case_list};

const THUMBPRINT: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const BY_BROWSER: ComputerChangeStep = ComputerChangeStep::Connected {
    by: ConnectedBy::Browser,
    is_new: true,
};

fn change(owner: UserId, step: ComputerChangeStep) -> ComputerChange {
    ComputerChange {
        event: Uuid::now_v7(),
        owner,
        computer: ComputerId(Uuid::from_u128(7)),
        key_thumbprint: THUMBPRINT.to_owned(),
        name: "Ada's desk".to_owned(),
        step,
        at: "2026-12-20T09:30:00Z".parse().unwrap(),
    }
}

fn changes(records: &[AuditRecord]) -> Vec<(ActorKind, &ComputerChanged)> {
    of_kind(records, "computer.changed")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::ComputerChanged(changed) => (record.actor.kind, changed),
            other => panic!("not a record of a computer: {other:?}"),
        })
        .collect()
}

async fn each_change_of_a_computer_is_one_record<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await.user;
    let by_code = ComputerChangeStep::Connected {
        by: ConnectedBy::Code,
        is_new: false,
    };
    let steps = [
        BY_BROWSER,
        by_code,
        ComputerChangeStep::Renamed,
        ComputerChangeStep::Ended(EndedBy::Owner),
        ComputerChangeStep::Ended(EndedBy::Computer),
        ComputerChangeStep::Ended(EndedBy::Time),
        ComputerChangeStep::Ended(EndedBy::Operator),
    ];
    for step in steps {
        let change = change(owner, step);
        world.svc.computer_changed(change.clone()).await.unwrap();
        // The worker sends it again when the answer got lost.
        world.svc.computer_changed(change).await.unwrap();
    }

    let records = records(&world).await;
    let expected = |actor, change, connected_by, ended_by| {
        let changed = ComputerChanged {
            computer_id: Uuid::from_u128(7),
            owner: owner.0,
            change,
            key_thumbprint: THUMBPRINT.to_owned(),
            // A record of the server is never sealed, so it holds no name.
            name: (actor == ActorKind::Person).then(|| "Ada's desk".to_owned()),
            connected_by,
            ended_by,
        };
        (actor, changed)
    };
    use ActorKind::{Person, Service};
    let found: Vec<_> = changes(&records)
        .into_iter()
        .map(|(actor, changed)| (actor, changed.clone()))
        .collect();
    assert_eq!(
        found,
        [
            expected(
                Person,
                ComputerStep::Connected,
                Some(ConnectedBy::Browser),
                None
            ),
            expected(
                Person,
                ComputerStep::Connected,
                Some(ConnectedBy::Code),
                None
            ),
            expected(Person, ComputerStep::Renamed, None, None),
            expected(
                Person,
                ComputerStep::Disconnected,
                None,
                Some(EndedBy::Owner)
            ),
            expected(
                Service,
                ComputerStep::Disconnected,
                None,
                Some(EndedBy::Computer)
            ),
            expected(Service, ComputerStep::Expired, None, Some(EndedBy::Time)),
            expected(
                Service,
                ComputerStep::Disconnected,
                None,
                Some(EndedBy::Operator)
            ),
        ]
    );
}

async fn metadata_leaves_out_the_name_of_a_computer<B: Backend>(backend: &B) {
    let config = AuditConfig {
        content: Content::Metadata,
        ..system_only()
    };
    let world = audited(backend, config).await;
    let owner = world.person().await.user;
    world
        .svc
        .computer_changed(change(owner, BY_BROWSER))
        .await
        .unwrap();

    let records = records(&world).await;
    assert_eq!(changes(&records)[0].1.name, None);
    let line = serde_json::to_string(&records[0]).unwrap();
    assert!(!line.contains("Ada"), "{line}");
}

async fn an_owner_who_opted_out_still_has_computers_in_the_trail<B: Backend>(backend: &B) {
    let config = AuditConfig {
        include: vec![EventFamily::System],
        ..people_may_opt_out()
    };
    let world = audited(backend, config).await;
    let owner = world.person().await;
    opt_out(&world, &owner).await;
    let connected = change(owner.user, BY_BROWSER);
    world.svc.computer_changed(connected).await.unwrap();
    assert_eq!(changes(&records(&world).await).len(), 1);
}

async fn a_computer_is_recorded_only_with_audit_and_its_family_on<B: Backend>(backend: &B) {
    let messages = AuditConfig {
        include: vec![EventFamily::Messages],
        ..enabled()
    };
    for config in [AuditConfig::default(), messages] {
        let world = audited(backend, config).await;
        let owner = world.person().await.user;
        let connected = change(owner, BY_BROWSER);
        world.svc.computer_changed(connected).await.unwrap();
        assert!(changes(&records(&world).await).is_empty());
    }
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        each_change_of_a_computer_is_one_record,
        metadata_leaves_out_the_name_of_a_computer,
        an_owner_who_opted_out_still_has_computers_in_the_trail,
        a_computer_is_recorded_only_with_audit_and_its_family_on,
    ]
}
